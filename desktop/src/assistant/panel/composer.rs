//! Composer input, preset chips, pasted image attachments + lightbox, and
//! send/stop dispatch matching Stable's `AssistantComposer.vue` and
//! `AgentAssistantPanel.vue`.
use super::{
    Pasted, SendMessage, Target, focus_composer, header, key_of, picker, selected_instance,
    sign_in_needed, text,
};
use crate::ui::ControlStates as _;
use crate::{
    application::update,
    assistant::{
        attachments,
        chat::{DocumentTab, Key, Outgoing, Status},
        mcp,
        runtime::{self, Assistant, Catalog, DraftSnapshot, Panel, PendingSend},
        workspace::Guard,
    },
    field::Field,
    shell::{
        commands::{Action, PasteImage},
        settings::Settings,
        status::{Message as _, Voice},
        theme::{KeyboardControl, Theme},
    },
    ui::{IconButton, Popover, TooltipExt as _, tokens},
};
use gpui::{
    AnyElement, App, ClickEvent, Entity, EntityInputHandler as _, FocusHandle, Focusable,
    KeyDownEvent, MouseButton, Role as A11y, SharedString, Window, deferred, div, prelude::*, px,
    rgba, svg,
};
use std::rc::Rc;

const THUMBNAIL_SIZE: f32 = 64.0;
const LIGHTBOX_PRIORITY: usize = 150;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PresetKind {
    AddBookmarks,
    NumberPages,
    DoBoth,
}

pub(super) struct Preset {
    pub id: &'static str,
    pub label_key: &'static str,
    pub description_key: Option<&'static str>,
    pub icon: &'static str,
    pub kind: PresetKind,
}

pub(super) const PRESETS: [Preset; 3] = [
    Preset {
        id: "add-bookmarks",
        label_key: "assistant.presetAddBookmarks",
        description_key: None,
        icon: "ph:bookmark",
        kind: PresetKind::AddBookmarks,
    },
    Preset {
        id: "number-pages",
        label_key: "assistant.presetNumberPages",
        description_key: None,
        icon: "ph:hash",
        kind: PresetKind::NumberPages,
    },
    Preset {
        id: "do-both",
        label_key: "assistant.presetDoBoth",
        description_key: Some("assistant.presetDoBothDescription"),
        icon: "ph:stack",
        kind: PresetKind::DoBoth,
    },
];

const LEAVE_UNSAVED_INSTRUCTION: &str = "Do not call file.save for this task (this overrides any general rule to save after verified writes). Leave the document unsaved after verifying the changes so the user can review the result first and undo it if needed.";

pub(super) fn workflow(prompt: &str) -> &'static str {
    mcp::contract()
        .prompt_texts
        .get(prompt)
        .and_then(|t| t.as_str())
        .unwrap_or_default()
}

fn without_auto_save(prompt: &str) -> String {
    workflow(prompt).replace(
        "and save with file.save only after a verified write.",
        "to verify the write.",
    )
}

pub(super) fn preset_workflow(kind: PresetKind) -> String {
    match kind {
        PresetKind::AddBookmarks => format!(
            "{}\n{LEAVE_UNSAVED_INSTRUCTION}",
            without_auto_save("evb_rebuild_verified_bookmarks"),
        ),
        PresetKind::NumberPages => format!(
            "{}\n{LEAVE_UNSAVED_INSTRUCTION}",
            without_auto_save("evb_number_pages_from_printed_pages"),
        ),
        PresetKind::DoBoth => format!(
            "First number the pages so page labels match the printed numbering, then add bookmarks using those updated page labels.\n\nStep 1: Number pages:\n{}\n\nStep 2: Add bookmarks:\n{}\n\n{LEAVE_UNSAVED_INSTRUCTION}",
            without_auto_save("evb_number_pages_from_printed_pages"),
            without_auto_save("evb_rebuild_verified_bookmarks"),
        ),
    }
}

/// Content width inside the composer field for a panel of `panel_width` px:
/// subtracts the panel border (1 px), composer outer horizontal margins (24 px),
/// composer card borders (2 px), and inner input horizontal padding (24 px).
pub(super) fn composer_field_width(panel_width: f32) -> f32 {
    (panel_width - 1. - 24. - 2. - 24.).max(1.)
}

pub(super) fn sync_composer_width(field: &Entity<Field>, panel_width: f32, cx: &mut App) {
    let width = composer_field_width(panel_width);
    field.update(cx, |field, cx| field.set_composer_layout(width, cx));
}

fn guard_of(target: &Target, cx: &App) -> Option<Guard> {
    let state = target.viewer.read(cx).agent_tab(cx);
    (state.path.is_some() && state.instance == target.owner.document).then(|| Guard {
        tab_id: target.owner.tab.clone(),
        instance: state.instance,
        content: state.content,
    })
}

/// Sends `outgoing` for the tab's document; a refusal stays in the composer.
pub(super) fn deliver_in_window(
    owner: &DocumentTab,
    window_id: u64,
    guard: Guard,
    outgoing: Outgoing,
    cx: &mut App,
) -> bool {
    if !update::accepting(cx) {
        return false;
    }
    let Some(instance) = selected_instance(owner, cx).filter(|i| {
        i.enabled
            && sign_in_needed(i, cx).is_none()
            && !cx
                .global::<Assistant>()
                .catalogs
                .get(&i.id)
                .is_some_and(Catalog::is_failed)
    }) else {
        return false;
    };
    let live = runtime::live_window(owner, window_id, cx);
    let key = Key {
        instance: instance.id.clone(),
        owner: owner.clone(),
    };
    let strings = cx.global::<Settings>().active.strings.clone();
    let Some(chats) = runtime::chats(cx) else {
        return false;
    };
    let error = match live {
        Some(live_window) => chats
            .send(&key, &instance, live_window, guard, outgoing)
            .err()
            .map(|refused| refused.render(&strings)),
        None => Some(strings.text("dialogs.agentAssistant.noDocumentTab").into()),
    };
    let sent = error.is_none();
    if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(owner) {
        if let Some(message) = error {
            panel.error = Some(message);
        } else {
            // The conversation stays with its provider, whatever is switched on later.
            if panel.instance.as_deref() != Some(key.instance.as_str()) {
                panel.copied = None;
            }
            panel.instance = Some(key.instance);
        }
    }
    runtime::trace(cx);
    cx.refresh_windows();
    sent
}

pub(super) fn deliver(
    target: &Target,
    outgoing: Outgoing,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let Some(guard) = guard_of(target, cx) else {
        return false;
    };
    deliver_in_window(
        &target.owner,
        window.window_handle().window_id().as_u64(),
        guard,
        outgoing,
        cx,
    )
}

pub(super) fn empty_message(field: &Field) -> bool {
    field.entry().is_some_and(|t| t.trim().is_empty())
}

pub(super) fn current_draft(panel: &Panel, cx: &App) -> DraftSnapshot {
    DraftSnapshot(
        panel.field.read(cx).text().to_owned(),
        panel.images.iter().map(|i| i.attachment.id).collect(),
    )
}

fn clear_composer_after_send(owner: &DocumentTab, expected: Option<&DraftSnapshot>, cx: &mut App) {
    let field = cx
        .global::<Assistant>()
        .panels
        .get(owner)
        .filter(|p| expected.is_none_or(|s| current_draft(p, cx) == *s))
        .map(|p| p.field.clone());
    let Some(field) = field else { return };
    field.update(cx, |field, cx| field.clear_text(cx));
    if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(owner) {
        panel.images.clear();
        panel.expanded_image = None;
        panel.error = None;
    }
}

fn queue_pending(
    target: &Target,
    instance: Option<String>,
    outgoing: Outgoing,
    draft: Option<DraftSnapshot>,
    window: &Window,
    cx: &mut App,
) -> Option<Outgoing> {
    if !update::accepting(cx) {
        return None;
    }
    let waiting = instance.as_deref().is_none_or(|id| {
        matches!(
            cx.global::<Assistant>().catalogs.get(id),
            Some(Catalog::Checking)
        )
    });
    if !waiting {
        return Some(outgoing);
    }
    let Some(guard) = guard_of(target, cx) else {
        return Some(outgoing);
    };
    if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(&target.owner)
        && panel.open
        && panel.pending_send.is_none()
    {
        panel.pending_send = Some(PendingSend {
            instance,
            guard,
            window_id: window.window_handle().window_id().as_u64(),
            outgoing,
            draft,
        });
    }
    cx.refresh_windows();
    None
}

pub(super) fn complete_pending_send(owner: DocumentTab, mut pending: PendingSend, cx: &mut App) {
    let ok = cx
        .global::<Assistant>()
        .panels
        .get(&owner)
        .is_some_and(|p| {
            p.open
                && !p.field.read(cx).is_composing()
                && pending
                    .draft
                    .as_ref()
                    .is_none_or(|s| current_draft(p, cx) == *s)
        });
    let Some(expected) = pending.instance.as_deref().filter(|_| ok) else {
        return;
    };
    let Some(instance) = selected_instance(&owner, cx).filter(|i| i.id == expected && i.enabled)
    else {
        return;
    };
    if sign_in_needed(&instance, cx).is_some()
        || matches!(
            cx.global::<Assistant>().catalogs.get(&instance.id),
            Some(Catalog::Checking | Catalog::Blocked(_) | Catalog::Failed(_))
        )
    {
        return;
    }
    pending.outgoing.settings = runtime::settings_for(&owner, &instance, cx);
    if deliver_in_window(
        &owner,
        pending.window_id,
        pending.guard,
        pending.outgoing,
        cx,
    ) && let Some(snap) = pending.draft.as_ref()
    {
        clear_composer_after_send(&owner, Some(snap), cx);
    }
}

/// The composer's draft and images. While a turn runs this steers it.
pub(super) fn send(target: &Target, window: &mut Window, cx: &mut App) {
    let first_candidate = header::chooser_candidates(&target.owner, cx)
        .0
        .into_iter()
        .find(|i| cx.global::<Assistant>().is_found(i))
        .map(|i| i.id);
    let Some((action_focus, images, draft, chooser_focus)) = cx
        .global::<Assistant>()
        .panels
        .get(&target.owner)
        .filter(|p| p.open && p.pending_send.is_none() && !p.field.read(cx).is_composing())
        .map(|p| {
            (
                p.buttons[2].clone(),
                p.images
                    .iter()
                    .map(|i| i.attachment.clone())
                    .collect::<Vec<_>>(),
                current_draft(p, cx),
                first_candidate
                    .as_deref()
                    .and_then(|id| p.chooser_focus.get(id).cloned()),
            )
        })
    else {
        return;
    };
    let message = draft.0.trim().to_owned();
    if message.is_empty() && images.is_empty() {
        return;
    }
    let (instance_id, settings) = match selected_instance(&target.owner, cx) {
        Some(i) if i.enabled => (
            Some(i.id.clone()),
            runtime::settings_for(&target.owner, &i, cx),
        ),
        Some(_) => return,
        None => {
            let state = target.viewer.read(cx).agent_tab(cx);
            if state.path.is_none()
                || state.instance != target.owner.document
                || !header::awaiting_choice(&target.owner, cx)
            {
                return;
            }
            if let Some(handle) = chooser_focus {
                window.focus(&handle, cx);
            } else if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(&target.owner) {
                panel.focus_chooser = true;
            }
            (None, Default::default())
        }
    };
    let outgoing = Outgoing {
        leave_unsaved: false,
        shown: message.clone(),
        text: message,
        images,
        settings,
    };
    let Some(outgoing) = queue_pending(
        target,
        instance_id,
        outgoing,
        Some(draft.clone()),
        window,
        cx,
    ) else {
        return;
    };
    let action_was_focused = action_focus.is_focused(window);
    if deliver(target, outgoing, window, cx) {
        clear_composer_after_send(&target.owner, Some(&draft), cx);
        if action_was_focused {
            focus_composer(&target.owner, window, cx);
        }
        runtime::trace(cx);
        cx.refresh_windows();
    }
}

/// A preset sends its label, which the transcript shows, with its workflow.
/// The composer keeps what is being typed.
pub(super) fn send_preset(
    target: &Target,
    label: String,
    kind: PresetKind,
    window: &mut Window,
    cx: &mut App,
) {
    if cx
        .global::<Assistant>()
        .panels
        .get(&target.owner)
        .is_none_or(|p| !p.open || p.pending_send.is_some())
    {
        return;
    }
    let Some(instance) = selected_instance(&target.owner, cx).filter(|i| i.enabled) else {
        return;
    };
    let outgoing = Outgoing {
        leave_unsaved: true,
        text: format!("{label}\n\n{}", preset_workflow(kind)),
        shown: label,
        images: Vec::new(),
        settings: runtime::settings_for(&target.owner, &instance, cx),
    };
    let Some(outgoing) = queue_pending(target, Some(instance.id), outgoing, None, window, cx)
    else {
        return;
    };
    deliver(target, outgoing, window, cx);
}

/// Resends the latest user message in this conversation without touching the
/// composer's unsent draft, matching Stable's `retry()`.
pub(super) fn retry_last(target: &Target, error_index: usize, window: &mut Window, cx: &mut App) {
    if cx
        .global::<Assistant>()
        .panels
        .get(&target.owner)
        .is_none_or(|p| !p.open || p.pending_send.is_some())
    {
        return;
    }
    let Some((key, _)) = key_of(target, cx) else {
        return;
    };
    let Some(last_user) = cx
        .global::<Assistant>()
        .chats
        .as_ref()
        .and_then(|chats| chats.get(&key))
        .and_then(|chat| super::timeline::retry_message(chat, error_index))
        .cloned()
    else {
        return;
    };
    let Some(instance) = selected_instance(&target.owner, cx).filter(|i| i.enabled) else {
        return;
    };
    let outgoing = Outgoing {
        leave_unsaved: last_user.preset_text.is_some(),
        shown: last_user.text.clone(),
        text: last_user.preset_text.unwrap_or(last_user.text),
        images: Vec::new(),
        settings: runtime::settings_for(&target.owner, &instance, cx),
    };
    let Some(outgoing) = queue_pending(target, Some(instance.id), outgoing, None, window, cx)
    else {
        return;
    };
    deliver(target, outgoing, window, cx);
}

static NEXT_IMAGE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Ordinary Cmd/Ctrl+V inside the composer: attaches an image-only clipboard
/// (preserving refusal feedback), but lets mixed text+picture clipboards (such
/// as spreadsheet cells with a preview) fall through to the text field.
pub(super) fn paste_image(owner: &DocumentTab, cx: &mut App) -> bool {
    let Some(item) = cx.read_from_clipboard() else {
        return false;
    };
    if item.text().is_some_and(|t| !t.is_empty()) {
        return false;
    }
    admit_clipboard_images(owner, &item, cx)
}

/// Explicit image paste in the composer (Shift+Cmd/Ctrl+V or the footer button):
/// asks the platform specifically for a picture so mixed text+picture copies
/// (such as browser Copy Image) can be attached without replacing prompt text.
pub(super) fn paste_image_explicit(owner: &DocumentTab, cx: &mut App) -> bool {
    let Some(item) = evb_pointer::clipboard::Wanted::Picture.read(|| cx.read_from_clipboard())
    else {
        return false;
    };
    admit_clipboard_images(owner, &item, cx)
}

fn admit_clipboard_images(owner: &DocumentTab, item: &gpui::ClipboardItem, cx: &mut App) -> bool {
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
    let mut added_any = false;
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
            Ok(attachment) => {
                panel.images.push(Pasted {
                    attachment,
                    thumb: std::sync::Arc::new(image),
                });
                added_any = true;
            }
            Err(refused) => {
                let limit = refused == attachments::Refused::Limit;
                panel.error = Some(refused.render(&strings));
                if limit {
                    break;
                }
            }
        }
    }
    if added_any
        && panel
            .pending_send
            .as_ref()
            .is_some_and(|p| p.draft.is_some())
    {
        panel.pending_send = None;
    }
    runtime::trace(cx);
    cx.refresh_windows();
    true
}

pub(super) fn remove_image(owner: &DocumentTab, id: u64, window: &mut Window, cx: &mut App) {
    if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(owner) {
        let before = panel.images.len();
        panel.images.retain(|i| i.attachment.id != id);
        if panel.images.len() != before
            && panel
                .pending_send
                .as_ref()
                .is_some_and(|p| p.draft.is_some())
        {
            panel.pending_send = None;
        }
        if let Some(idx) = panel.expanded_image
            && idx >= panel.images.len()
        {
            panel.expanded_image = panel.images.len().checked_sub(1);
        }
        panel.error = None;
    }
    focus_composer(owner, window, cx);
    runtime::trace(cx);
    cx.refresh_windows();
}

pub(super) fn open_image_preview(owner: &DocumentTab, index: usize, cx: &mut App) {
    if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(owner)
        && index < panel.images.len()
    {
        panel.expanded_image = Some(index);
    }
    cx.refresh_windows();
}

pub(super) fn close_image_preview(owner: &DocumentTab, cx: &mut App) {
    if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(owner) {
        panel.expanded_image = None;
    }
    cx.refresh_windows();
}

pub(super) fn step_image_preview(owner: &DocumentTab, step: isize, cx: &mut App) {
    if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(owner)
        && let Some(current) = panel.expanded_image
        && !panel.images.is_empty()
    {
        let len = panel.images.len() as isize;
        let next = (current as isize + step).rem_euclid(len) as usize;
        panel.expanded_image = Some(next);
    }
    cx.refresh_windows();
}

pub(super) fn stop(target: &Target, bound_key: &Key, bound_turn: Option<u64>, cx: &mut App) {
    let Some((current_key, _)) = key_of(target, cx) else {
        return;
    };
    if current_key != *bound_key {
        return;
    }
    let stopped = cx
        .global_mut::<Assistant>()
        .chats
        .as_mut()
        .is_some_and(|chats| chats.stop_turn(bound_key, bound_turn));
    if !stopped {
        return;
    }
    if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(&target.owner) {
        panel.pending_send = None;
    }
    runtime::trace(cx);
    cx.refresh_windows();
}

fn attachment_to_pasted(attachment: attachments::Attachment) -> Pasted {
    let format = match attachment.mime.as_str() {
        "image/jpeg" | "image/jpg" => gpui::ImageFormat::Jpeg,
        "image/webp" => gpui::ImageFormat::Webp,
        "image/gif" => gpui::ImageFormat::Gif,
        "image/bmp" => gpui::ImageFormat::Bmp,
        "image/tiff" => gpui::ImageFormat::Tiff,
        "image/svg+xml" => gpui::ImageFormat::Svg,
        _ => gpui::ImageFormat::Png,
    };
    let thumb = std::sync::Arc::new(gpui::Image::from_bytes(format, (*attachment.bytes).clone()));
    Pasted { attachment, thumb }
}

/// Restores `outgoing` into the composer without overwriting newer typing:
/// fills an empty composer directly, or appends text and images up to the limit
/// (returning any excess images so nothing is lost).
fn apply_outgoing_to_composer(
    owner: &DocumentTab,
    mut outgoing: Outgoing,
    window: &mut Window,
    cx: &mut App,
) -> Option<Outgoing> {
    let (field, existing_text, existing_images, composing) =
        cx.global::<Assistant>().panels.get(owner).map(|p| {
            let f = p.field.read(cx);
            (
                p.field.clone(),
                f.text().to_owned(),
                p.images.len(),
                f.is_composing(),
            )
        })?;
    if composing {
        return Some(outgoing);
    }
    let merged_text = match (
        existing_text.trim().is_empty(),
        outgoing.shown.trim().is_empty(),
    ) {
        (true, _) => outgoing.shown.clone(),
        (false, true) => existing_text,
        (false, false) => format!("{existing_text}\n\n{}", outgoing.shown),
    };
    if !outgoing.shown.trim().is_empty() {
        let current_len = field.read(cx).text().len();
        field.update(cx, |field, cx| {
            field.replace_text_in_range(Some(0..current_len), &merged_text, window, cx);
        });
        if field.read(cx).text() != merged_text {
            return Some(outgoing);
        }
    }
    let room = attachments::MAX_IMAGES.saturating_sub(existing_images);
    let excess: Vec<_> = outgoing
        .images
        .drain(room.min(outgoing.images.len())..)
        .collect();
    let to_add: Vec<_> = outgoing
        .images
        .into_iter()
        .map(attachment_to_pasted)
        .collect();
    let strings = cx.global::<Settings>().active.strings.clone();
    if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(owner) {
        panel.images.extend(to_add);
        panel.error = (!excess.is_empty()).then(|| attachments::Refused::Limit.render(&strings));
    }
    focus_composer(owner, window, cx);
    (!excess.is_empty()).then(|| Outgoing {
        images: excess,
        settings: outgoing.settings,
        ..Outgoing::default()
    })
}

/// Cancels one waiting message bound to its exact conversation and submission id:
/// does nothing if the displayed conversation changed or that entry already started.
/// Returns text and images directly to an empty composer, or parks them in
/// `panel.stashed_drafts` without a confirmation dialog so newer typing is preserved.
pub(super) fn cancel_waiting(
    target: &Target,
    bound_key: &Key,
    submission_id: u64,
    window: &mut Window,
    cx: &mut App,
) {
    let Some((current_key, _)) = key_of(target, cx) else {
        return;
    };
    if current_key != *bound_key {
        return;
    }
    let (outgoing, remaining) = {
        let Some(chats) = cx.global_mut::<Assistant>().chats.as_mut() else {
            return;
        };
        let Some(outgoing) = chats.cancel_queued(bound_key, submission_id) else {
            return;
        };
        (
            outgoing,
            chats.get(bound_key).map_or(0, |c| c.queued_entries().len()),
        )
    };
    let empty = cx
        .global::<Assistant>()
        .panels
        .get(&target.owner)
        .is_some_and(|p| empty_message(p.field.read(cx)) && p.images.is_empty());
    if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(&target.owner)
        && remaining <= 1
    {
        panel.waiting_expanded = false;
    }
    let stash = if empty {
        apply_outgoing_to_composer(&target.owner, outgoing, window, cx)
    } else {
        Some(outgoing)
    };
    if let Some(draft) = stash
        && let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(&target.owner)
    {
        panel.stashed_drafts.push(draft);
    }
    runtime::trace(cx);
    cx.refresh_windows();
}

pub(super) fn restore_stashed(
    owner: &DocumentTab,
    index: usize,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(outgoing) = cx
        .global::<Assistant>()
        .panels
        .get(owner)
        .filter(|p| !p.field.read(cx).is_composing())
        .and_then(|p| p.stashed_drafts.get(index).cloned())
    else {
        return;
    };
    let leftover = apply_outgoing_to_composer(owner, outgoing, window, cx);
    if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(owner)
        && index < panel.stashed_drafts.len()
    {
        match leftover {
            None => {
                panel.stashed_drafts.remove(index);
            }
            Some(remaining) => {
                panel.stashed_drafts[index] = remaining;
            }
        }
    }
    runtime::trace(cx);
    cx.refresh_windows();
}

pub(super) fn dismiss_stashed(owner: &DocumentTab, index: usize, cx: &mut App) {
    if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(owner)
        && index < panel.stashed_drafts.len()
    {
        panel.stashed_drafts.remove(index);
    }
    cx.refresh_windows();
}

fn preview_line(shown: &str, image_count: usize, cx: &App) -> String {
    let trimmed = shown.split_whitespace().collect::<Vec<_>>().join(" ");
    match (trimmed.is_empty(), image_count) {
        (true, 0) => String::new(),
        (true, n) => format!("{} ({n})", text(cx, "assistant.imageAttachments")),
        (false, 0) => trimmed,
        (false, n) => format!("{trimmed} · {n}"),
    }
}

fn strip_button(
    id: impl Into<gpui::ElementId>,
    selector: String,
    label: String,
    theme: Theme,
    on_activate: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .debug_selector(move || selector.clone())
        .role(A11y::Button)
        .aria_label(SharedString::from(label))
        .keyboard_control(theme)
        .flex_none()
        .rounded(px(tokens::RADIUS_SM))
        .flex()
        .items_center()
        .justify_center()
        .control_states(theme.raised, false)
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
        .on_click(on_activate)
        .on_key_down(move |event: &KeyDownEvent, _, cx| {
            // GPUI makes the click itself when the key is released.
            if matches!(event.keystroke.key.as_str(), "enter" | "space")
                && !event.keystroke.modifiers.modified()
            {
                cx.stop_propagation();
            }
        })
}

fn strip_card(id: &'static str, bg: gpui::Hsla, theme: Theme) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .flex_none()
        .min_w_0()
        .mx(px(tokens::SPACE_9XL))
        .mt(px(tokens::SPACE_3XL))
        .rounded(px(tokens::RADIUS_2XL))
        .border_1()
        .border_color(theme.border)
        .bg(bg)
}

fn render_waiting_strip(
    target: Rc<Target>,
    conversation_key: Option<Key>,
    queued_items: Vec<(u64, String, usize)>,
    expanded: bool,
    theme: Theme,
    bg: gpui::Hsla,
    cx: &App,
) -> Option<AnyElement> {
    let bound_key = conversation_key?;
    if queued_items.is_empty() {
        return None;
    }
    let cancel_label = text(cx, "assistant.cancelWaiting");
    let count = queued_items.len();
    let mut strip = strip_card("assistant-waiting-strip", bg, theme)
        .flex()
        .flex_col();

    let row_item = |row_idx: usize, submission_id: u64, shown: String, images: usize| {
        let cancel_target = target.clone();
        let cancel_key = bound_key.clone();
        let label = cancel_label.clone();
        div()
            .id(("assistant-waiting-row", row_idx))
            .debug_selector(move || format!("assistant-waiting-row-{row_idx}"))
            .flex()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(px(tokens::SPACE_LG))
            .px(px(tokens::SPACE_7XL))
            .py(px(tokens::SPACE_MD))
            .when(row_idx > 0 || count > 1, |el| {
                el.border_t_1().border_color(theme.border)
            })
            .when(count == 1, |el| {
                el.child(
                    svg()
                        .path("ph:clock")
                        .size(px(tokens::ICON_SIZE_XS))
                        .flex_none()
                        .text_color(theme.muted),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(crate::ui::font_px(cx, tokens::TEXT_SIZE_KICKER))
                    .text_color(theme.muted)
                    .child(preview_line(&shown, images, cx)),
            )
            .child(
                strip_button(
                    SharedString::from(format!(
                        "assistant-waiting-cancel-{}-{submission_id}",
                        cancel_key.instance
                    )),
                    format!("assistant-waiting-cancel-{row_idx}"),
                    label.clone(),
                    theme,
                    move |event, window, cx| {
                        if crate::ui::icon_button::first_click(event.click_count()) {
                            cancel_waiting(&cancel_target, &cancel_key, submission_id, window, cx)
                        }
                    },
                )
                .size(px(20.0))
                .child(svg().path("ph:x").size(px(12.0)).text_color(theme.muted))
                .app_tooltip(SharedString::from(label), ""),
            )
    };

    if count == 1 {
        let (submission_id, shown, images) = queued_items.into_iter().next().unwrap();
        strip = strip.child(row_item(0, submission_id, shown, images));
    } else {
        let count_text = cx
            .global::<Settings>()
            .active
            .strings
            .count("assistant.waitingCount", count);
        let toggle_owner = target.owner.clone();
        strip = strip.child(
            strip_button(
                "assistant-waiting-toggle",
                "assistant-waiting-toggle".to_owned(),
                count_text.clone(),
                theme,
                move |_, _, cx| {
                    if let Some(p) = cx.global_mut::<Assistant>().panels.get_mut(&toggle_owner) {
                        p.waiting_expanded = !p.waiting_expanded;
                    }
                    cx.refresh_windows();
                },
            )
            .aria_expanded(expanded)
            .w_full()
            .min_w_0()
            .gap(px(tokens::SPACE_LG))
            .px(px(tokens::SPACE_7XL))
            .py(px(tokens::SPACE_MD))
            .text_size(crate::ui::font_px(cx, tokens::TEXT_SIZE_KICKER))
            .text_color(theme.muted)
            .child(
                svg()
                    .path("ph:clock")
                    .size(px(tokens::ICON_SIZE_XS))
                    .flex_none()
                    .text_color(theme.muted),
            )
            .child(div().flex_1().min_w_0().truncate().child(count_text))
            .child(crate::ui::motion::caret(
                svg()
                    .size(px(tokens::ICON_SIZE_XS))
                    .flex_none()
                    .text_color(theme.dimmed),
                expanded,
            )),
        );
        if expanded {
            for (row_idx, (submission_id, shown, images)) in queued_items.into_iter().enumerate() {
                strip = strip.child(row_item(row_idx, submission_id, shown, images));
            }
        }
    }
    Some(strip.into_any_element())
}

fn render_stashed_strip(
    owner: &DocumentTab,
    stashed_previews: Vec<(String, usize)>,
    theme: Theme,
    bg: gpui::Hsla,
    cx: &App,
) -> Option<AnyElement> {
    if stashed_previews.is_empty() {
        return None;
    }
    let count = stashed_previews.len();
    let last_idx = count - 1;
    let summary = if count == 1 {
        let p = preview_line(&stashed_previews[0].0, stashed_previews[0].1, cx);
        if p.is_empty() {
            cx.global::<Settings>()
                .active
                .strings
                .count("assistant.keptDrafts", 1)
        } else {
            p
        }
    } else {
        cx.global::<Settings>()
            .active
            .strings
            .count("assistant.keptDrafts", count)
    };
    let restore_label = text(cx, "assistant.restoreDraft");
    let dismiss_label = text(cx, "assistant.dismissKeptDraft");
    let restore_owner = owner.clone();
    let dismiss_owner = owner.clone();

    Some(
        strip_card("assistant-stashed-strip", bg, theme)
            .px(px(tokens::SPACE_7XL))
            .py(px(tokens::SPACE_MD))
            .flex()
            .items_center()
            .gap(px(tokens::SPACE_LG))
            .child(
                svg()
                    .path("ph:arrow-counter-clockwise")
                    .size(px(tokens::ICON_SIZE_XS))
                    .flex_none()
                    .text_color(theme.muted),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(crate::ui::font_px(cx, tokens::TEXT_SIZE_KICKER))
                    .text_color(theme.muted)
                    .child(summary),
            )
            .child(
                strip_button(
                    "assistant-stashed-restore",
                    "assistant-stashed-restore".to_owned(),
                    restore_label.clone(),
                    theme,
                    move |_, window, cx| restore_stashed(&restore_owner, last_idx, window, cx),
                )
                .px(px(tokens::SPACE_LG))
                .py(px(tokens::SPACE_XS))
                .text_size(crate::ui::font_px(cx, tokens::TEXT_SIZE_KICKER))
                .text_color(theme.text)
                .child(restore_label),
            )
            .child(
                strip_button(
                    "assistant-stashed-dismiss",
                    "assistant-stashed-dismiss".to_owned(),
                    dismiss_label.clone(),
                    theme,
                    move |event, _, cx| {
                        if crate::ui::icon_button::first_click(event.click_count()) {
                            dismiss_stashed(&dismiss_owner, last_idx, cx);
                        }
                    },
                )
                .size(px(20.0))
                .child(svg().path("ph:x").size(px(12.0)).text_color(theme.muted))
                .app_tooltip(SharedString::from(dismiss_label), ""),
            )
            .into_any_element(),
    )
}

#[allow(clippy::too_many_arguments)]
fn composer_round_button(
    id: impl Into<gpui::ElementId>,
    selector: &'static str,
    icon: &'static str,
    label: String,
    disabled: bool,
    focus: FocusHandle,
    bg: gpui::Hsla,
    border: Option<gpui::Hsla>,
    fg: gpui::Hsla,
    theme: Theme,
    on_activate: impl Fn(&mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let act = Rc::new(on_activate);
    let key_act = act.clone();
    div()
        .id(id)
        .debug_selector(move || selector.to_owned())
        .role(A11y::Button)
        .aria_label(SharedString::from(label.clone()))
        .flex_none()
        .size(px(tokens::CONTROL_HEIGHT_SM))
        .rounded(px(tokens::RADIUS_FULL))
        .bg(bg)
        .when_some(border, |el, color| el.border_1().border_color(color))
        .flex()
        .items_center()
        .justify_center()
        .when(disabled, |el| {
            el.opacity(tokens::TOOLBAR_CONTROL_DISABLED_OPACITY)
                .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                .cursor_default()
        })
        .when(!disabled, |el| {
            el.track_focus(&focus.tab_stop(true))
                .keyboard_control(theme)
                .hover(|s| s.opacity(0.9))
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
        })
        .child(
            svg()
                .path(icon)
                .size(px(tokens::ICON_SIZE_MD))
                .text_color(fg),
        )
        .app_tooltip(SharedString::from(label), "")
}

/// Renders compact outline preset chips (`Add bookmarks`, `Number pages`, `Do both`),
/// wrapping cleanly onto a second row when narrow.
pub(super) fn render_presets(
    target: Rc<Target>,
    disabled: bool,
    theme: Theme,
    cx: &App,
) -> AnyElement {
    let disabled = disabled || !update::accepting(cx);
    let palette = crate::ui::contrast::palette(cx.global::<Settings>().active.dark);
    let mut row = div()
        .id("assistant-presets")
        .debug_selector(|| "assistant-presets".to_owned())
        .w_full()
        .min_w_0()
        .flex()
        .flex_wrap()
        .justify_center()
        .gap(px(tokens::SPACE_SM));
    for (index, preset) in PRESETS.iter().enumerate() {
        let label = text(cx, preset.label_key);
        let description = preset.description_key.map(|key| text(cx, key));
        let accessible_name = description.clone().unwrap_or_else(|| label.clone());
        let preset_target = target.clone();
        let key_target = target.clone();
        let sent = accessible_name.clone();
        let key_sent = accessible_name.clone();
        let kind = preset.kind;
        let selector = preset.id;
        row = row.child(
            div()
                .id(("assistant-preset", index))
                .debug_selector(move || selector.to_owned())
                .role(A11y::Button)
                .aria_label(SharedString::from(accessible_name))
                .max_w_full()
                .flex()
                .items_center()
                .gap(px(tokens::SPACE_SM))
                .px(px(tokens::SPACE_3XL))
                .h(crate::ui::font_px(cx, tokens::CONTROL_HEIGHT_XS))
                .rounded(px(tokens::RADIUS_SM))
                .border_1()
                .border_color(theme.strong_border)
                .bg(rgba(palette.bg))
                .text_size(crate::ui::font_px(cx, tokens::TEXT_SIZE_KICKER))
                .text_color(theme.text)
                .when(disabled, |el| {
                    el.opacity(tokens::OPACITY_DISABLED)
                        .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                        .cursor_default()
                })
                .when(!disabled, |el| {
                    el.keyboard_control(theme)
                        .control_states(theme.raised, false)
                        .on_click(move |_: &ClickEvent, window, cx| {
                            send_preset(&preset_target, sent.clone(), kind, window, cx);
                        })
                        .on_key_down(move |event: &KeyDownEvent, window, cx| {
                            if matches!(event.keystroke.key.as_str(), "enter" | "space")
                                && !event.keystroke.modifiers.modified()
                            {
                                send_preset(&key_target, key_sent.clone(), kind, window, cx);
                                cx.stop_propagation();
                            }
                        })
                })
                .when_some(description, |el, desc| {
                    el.app_tooltip(SharedString::from(desc), "")
                })
                .child(
                    svg()
                        .path(preset.icon)
                        .size(px(tokens::ICON_SIZE_XS))
                        .flex_none()
                        .text_color(theme.text),
                )
                .child(div().whitespace_nowrap().child(label)),
        );
    }
    row.into_any_element()
}

pub(super) fn provider_disabled_reason(
    owner: &DocumentTab,
    has_document: bool,
    cx: &App,
) -> Option<String> {
    if !has_document {
        return Some(text(cx, "assistant.noDocumentDescription"));
    }
    let Some(instance) = selected_instance(owner, cx) else {
        return Some(text(cx, "assistant.instanceMissing"));
    };
    if !instance.enabled {
        return Some(text(cx, "assistant.instanceDisabled"));
    }
    if sign_in_needed(&instance, cx).is_some() {
        return Some(text(cx, "assistant.signInRequired"));
    }
    if let Some(reason) = cx
        .global::<Assistant>()
        .catalogs
        .get(&instance.id)
        .and_then(|c| c.reason(&instance, &cx.global::<Settings>().active.strings))
    {
        return Some(reason);
    }
    None
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_composer(
    owner: &DocumentTab,
    target: Rc<Target>,
    conversation_key: Option<Key>,
    active_turn: Option<u64>,
    has_document: bool,
    waiting_on_check: bool,
    status: Option<&Status>,
    field: Entity<Field>,
    popover_entity: Entity<Popover>,
    paste_image_focus: FocusHandle,
    send_focus: FocusHandle,
    stop_focus: FocusHandle,
    pasted: Vec<(u64, String, std::sync::Arc<gpui::Image>)>,
    queued_items: Vec<(u64, String, usize)>,
    waiting_expanded: bool,
    stashed_previews: Vec<(String, usize)>,
    composer_error: Option<String>,
    provider_notice: Option<AnyElement>,
    theme: Theme,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let dark = cx.global::<Settings>().active.dark;
    let palette = crate::ui::contrast::palette(dark);
    let primary_fg: gpui::Hsla = rgba(palette.primary_fg).into();
    let strip_bg: gpui::Hsla = rgba(palette.bg_muted).into();

    let busy = status
        .is_some_and(|s| matches!(s, Status::Starting | Status::Streaming | Status::Stopping));
    let stopping = status.is_some_and(|s| matches!(s, Status::Stopping));

    let field_read = field.read(cx);
    let composing = field_read.entry().is_none();
    let draft_empty = empty_message(field_read);
    let field_empty = field_read.text().is_empty() && !field_read.is_composing();
    let footer_padding = tokens::SPACE_3XL;
    let footer_gap = tokens::SPACE_3XL;
    let field_focus_handle = field_read.focus_handle(cx);

    let provider_reason = provider_disabled_reason(owner, has_document, cx);
    let awaiting_choice = has_document && header::awaiting_choice(owner, cx);
    let wait_key = if cx
        .global::<Assistant>()
        .panels
        .get(owner)
        .and_then(|p| p.pending_send.as_ref())
        .is_some_and(|p| p.instance.is_none())
    {
        "assistant.chooseProvider"
    } else {
        "assistant.checking"
    };
    let send_disabled_reason = (!update::accepting(cx))
        .then(|| text(cx, "updates.restartingStatus"))
        .or_else(|| {
            (!awaiting_choice)
                .then(|| provider_reason.clone())
                .flatten()
        })
        .or_else(|| waiting_on_check.then(|| text(cx, wait_key)))
        .or_else(|| {
            (composing || (draft_empty && pasted.is_empty()))
                .then(|| text(cx, "assistant.emptyDraft"))
        });

    // Send and Stop keep fixed side-by-side slots during a turn so typing the
    // first letter never shifts Stop under the pointer.
    let send_disabled = send_disabled_reason.is_some();
    let stop_disabled = !busy || stopping || conversation_key.is_none();
    if (send_disabled && send_focus.is_focused(window))
        || (stop_disabled && stop_focus.is_focused(window))
    {
        window.focus(&field_focus_handle, cx);
    }
    let field_focused = field_focus_handle.is_focused(window);
    let send_label = send_disabled_reason.clone().unwrap_or_else(|| {
        text(
            cx,
            if busy {
                "assistant.sendSteer"
            } else {
                "assistant.send"
            },
        )
    });
    let stop_label = text(cx, "assistant.stop");

    let send_target = target.clone();
    let send_button = composer_round_button(
        "assistant-send",
        "assistant-send",
        "ph:arrow-up",
        send_label,
        send_disabled,
        send_focus,
        theme.primary,
        None,
        primary_fg,
        theme,
        move |window, cx| send(&send_target, window, cx),
    );
    let stop_target = target.clone();
    let stop_key = conversation_key.clone();
    let stop_id = match (&stop_key, active_turn) {
        (Some(key), Some(turn)) => {
            SharedString::from(format!("assistant-stop-{}-{turn}", key.instance))
        }
        (Some(key), None) => SharedString::from(format!("assistant-stop-{}-start", key.instance)),
        (None, _) => SharedString::from("assistant-stop"),
    };
    let stop_button = busy.then(|| {
        composer_round_button(
            stop_id,
            "assistant-stop",
            "ph:stop",
            stop_label,
            stop_disabled,
            stop_focus,
            theme.elevated,
            Some(theme.strong_border),
            theme.text,
            theme,
            move |_, cx| {
                if let Some(bound_key) = stop_key.as_ref() {
                    stop(&stop_target, bound_key, active_turn, cx);
                }
            },
        )
        .child(crate::ui::stop_place::StopPlace)
    });

    let placeholder = if has_document {
        text(cx, "assistant.documentPlaceholder")
    } else {
        text(cx, "assistant.workspacePlaceholder")
    };

    let mut thumbs = div()
        .id("assistant-images")
        .role(A11y::List)
        .aria_label(SharedString::from(text(cx, "assistant.imageAttachments")))
        .flex()
        .flex_wrap()
        .gap(px(tokens::SPACE_3XL))
        .px(px(tokens::SPACE_12XL))
        .pt(px(tokens::SPACE_9XL));

    for (index, (id, name, thumb)) in pasted.iter().cloned().enumerate() {
        let preview_owner = owner.clone();
        let preview_key_owner = owner.clone();
        let remove_owner = owner.clone();
        let remove_key_owner = owner.clone();
        let preview_label = text(cx, "assistant.previewImage").replace("{name}", &name);
        let remove_label = text(cx, "assistant.removeImageAttachment").replace("{name}", &name);
        thumbs = thumbs.child(
            div()
                .id(("assistant-image", index))
                .role(A11y::ListItem)
                .relative()
                .size(px(THUMBNAIL_SIZE))
                .child(
                    div()
                        .id(("assistant-image-preview", index))
                        .role(A11y::Button)
                        .aria_label(SharedString::from(preview_label.clone()))
                        .keyboard_control(theme)
                        .size(px(THUMBNAIL_SIZE))
                        .rounded(px(tokens::RADIUS_2XL))
                        .border_1()
                        .border_color(theme.border)
                        .overflow_hidden()
                        .on_click(move |_: &ClickEvent, _, cx| {
                            open_image_preview(&preview_owner, index, cx);
                        })
                        .on_key_down(move |event: &KeyDownEvent, _, cx| {
                            if matches!(event.keystroke.key.as_str(), "enter" | "space")
                                && !event.keystroke.modifiers.modified()
                            {
                                open_image_preview(&preview_key_owner, index, cx);
                                cx.stop_propagation();
                            }
                        })
                        .child(
                            gpui::img(thumb)
                                .size(px(THUMBNAIL_SIZE))
                                .object_fit(gpui::ObjectFit::Cover),
                        )
                        .app_tooltip(SharedString::from(preview_label), ""),
                )
                .child(
                    div()
                        .id(("assistant-image-remove", index))
                        .role(A11y::Button)
                        .aria_label(SharedString::from(remove_label.clone()))
                        .keyboard_control(theme)
                        .absolute()
                        .top(px(-4.0))
                        .right(px(-4.0))
                        .size(px(20.0))
                        .rounded(px(tokens::RADIUS_FULL))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.chrome)
                        .flex()
                        .items_center()
                        .justify_center()
                        .control_states(theme.raised, false)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(move |event: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            if crate::ui::icon_button::first_click(event.click_count()) {
                                remove_image(&remove_owner, id, window, cx);
                            }
                        })
                        .on_key_down(move |event: &KeyDownEvent, window, cx| {
                            if matches!(event.keystroke.key.as_str(), "enter" | "space")
                                && !event.keystroke.modifiers.modified()
                            {
                                remove_image(&remove_key_owner, id, window, cx);
                                cx.stop_propagation();
                            }
                        })
                        .child(svg().path("ph:x").size(px(12.0)).text_color(theme.text))
                        .app_tooltip(SharedString::from(remove_label), ""),
                ),
        );
    }

    let picker_control = picker::render_picker_control(owner, &popover_entity, theme, window, cx);
    let paste_button_owner = owner.clone();
    let paste_image_button = IconButton::new(
        "assistant-paste-image",
        "ph:image",
        text(cx, "menu.pasteImageFromClipboard"),
    )
    .shortcut(Action::PasteImage.hint())
    .size(px(tokens::CONTROL_HEIGHT_SM))
    .icon_size(px(tokens::ICON_SIZE_MD))
    .icon_color(theme.muted)
    .states(theme.raised)
    .focus_handle(paste_image_focus)
    .on_click(move |_, window, cx| {
        paste_image_explicit(&paste_button_owner, cx);
        focus_composer(&paste_button_owner, window, cx);
    });
    let send_target = target.clone();
    let paste_owner = owner.clone();
    let explicit_paste_owner = owner.clone();

    field.update(cx, |field, _| {
        field.set_accessible_label(placeholder.clone())
    });
    let composer_card = div()
        .id("assistant-composer")
        .relative()
        .child(crate::ui::toast::button_row())
        .debug_selector(|| "assistant-composer".to_owned())
        .aria_label(SharedString::from(placeholder.clone()))
        .flex_none()
        .min_w_0()
        .mt(px(tokens::SPACE_3XL))
        .mx(px(tokens::SPACE_9XL))
        .mb(px(tokens::SPACE_9XL))
        .rounded(px(tokens::ASSISTANT_CARD_RADIUS))
        .border_1()
        .border_color(if field_focused {
            theme.primary
        } else {
            theme.border
        })
        .bg(theme.elevated)
        .flex()
        .flex_col()
        .when(!pasted.is_empty(), |d| d.child(thumbs))
        .child(
            div()
                .debug_selector(|| "assistant-composer-input".to_owned())
                .relative()
                .w_full()
                .min_w_0()
                .px(px(tokens::SPACE_9XL))
                .py(px(tokens::SPACE_12XL))
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    crate::ui::focus_on_press(&field_focus_handle, window, cx);
                })
                .when(field_empty, |el| {
                    el.child(
                        div()
                            .absolute()
                            .inset_0()
                            .px(px(tokens::SPACE_9XL))
                            .py(px(tokens::SPACE_12XL))
                            .overflow_hidden()
                            .text_size(crate::ui::font_px(cx, tokens::TEXT_SIZE_BODY))
                            .line_height(px(field.read(cx).paragraph_line_height()))
                            .text_color(theme.dimmed)
                            .child(placeholder),
                    )
                })
                .key_context("AssistantComposer")
                .capture_action(move |_: &crate::field::Paste, _, cx| {
                    if paste_image(&paste_owner, cx) {
                        cx.stop_propagation();
                    }
                })
                .capture_action(move |_: &PasteImage, _, cx| {
                    paste_image_explicit(&explicit_paste_owner, cx);
                    cx.stop_propagation();
                })
                .on_action(move |_: &SendMessage, window, cx| {
                    send(&send_target, window, cx);
                })
                .child(field),
        )
        .when_some(composer_error, |d, error| {
            d.child(
                div()
                    .id("assistant-composer-error")
                    .debug_selector(|| "assistant-composer-error".to_owned())
                    .message(Voice::Alert, error.clone())
                    .flex_none()
                    .max_h(px(f32::from(window.viewport_size().height) * 0.15))
                    .overflow_y_scroll()
                    .px(px(tokens::SPACE_12XL))
                    .py(px(tokens::SPACE_3XL))
                    .text_size(crate::ui::font_px(cx, tokens::TEXT_SIZE_KICKER))
                    .text_color(theme.error)
                    .whitespace_normal()
                    .child(error),
            )
        })
        .child(
            div()
                .id("assistant-composer-footer")
                .flex()
                .items_center()
                .justify_between()
                .gap(px(footer_gap))
                .px(px(footer_padding))
                .pb(px(footer_padding))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .flex()
                        .items_center()
                        .child(picker_control),
                )
                .child(
                    div()
                        .debug_selector(|| "assistant-composer-actions".to_owned())
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(footer_gap))
                        .child(paste_image_button)
                        .when_some(stop_button, |row, btn| row.child(btn))
                        .child(send_button),
                ),
        );

    let waiting_strip = render_waiting_strip(
        target,
        conversation_key,
        queued_items,
        waiting_expanded,
        theme,
        strip_bg,
        cx,
    );
    let stashed_strip = render_stashed_strip(owner, stashed_previews, theme, strip_bg, cx);

    if provider_notice.is_some() || waiting_strip.is_some() || stashed_strip.is_some() {
        div()
            .min_h_0()
            .flex_shrink(1.)
            .flex()
            .flex_col()
            .when_some(provider_notice, |col, notice| {
                col.child(
                    div()
                        .id("assistant-provider-notice-scroll")
                        .min_h_0()
                        .flex_shrink(1.)
                        .max_h(px(f32::from(window.viewport_size().height) * 0.25))
                        .overflow_y_scroll()
                        .child(notice),
                )
            })
            .when_some(waiting_strip, |col, strip| col.child(strip))
            .when_some(stashed_strip, |col, strip| col.child(strip))
            .child(composer_card)
            .into_any_element()
    } else {
        composer_card.into_any_element()
    }
}

/// Full-window image attachment lightbox matching Stable's `AgentAssistantPanel.vue`.
pub(super) fn render_lightbox(
    owner: &DocumentTab,
    pasted: &[(u64, String, std::sync::Arc<gpui::Image>)],
    expanded_index: Option<usize>,
    theme: Theme,
    window: &Window,
    cx: &App,
) -> Option<AnyElement> {
    let idx = expanded_index?;
    let (_, name, thumb) = pasted.get(idx)?.clone();
    let total = pasted.len();
    let dark = cx.global::<Settings>().active.dark;
    let palette = crate::ui::contrast::palette(dark);
    let overlay_bg = rgba(palette.assistant_image_overlay_bg);
    let overlay_fg: gpui::Hsla = rgba(palette.assistant_image_overlay_text).into();
    let caption = if total > 1 {
        text(cx, "assistant.imagePreviewPosition")
            .replace("{name}", &name)
            .replace("{current}", &(idx + 1).to_string())
            .replace("{total}", &total.to_string())
    } else {
        name
    };

    let viewport = window.viewport_size();
    let max_img_w =
        (f32::from(viewport.width) * 0.80).min(tokens::ASSISTANT_IMAGE_PREVIEW_MAX_WIDTH);
    let max_img_h = f32::from(viewport.height) * 0.82;

    let close_bg = owner.clone();
    let close_btn = owner.clone();
    let close_key = owner.clone();
    let prev_owner = owner.clone();
    let next_owner = owner.clone();
    let nav_key = owner.clone();
    let close_label = text(cx, "assistant.closeImagePreview");
    let prev_label = text(cx, "assistant.previousImage");
    let next_label = text(cx, "assistant.nextImage");

    let overlay = div()
        .id("assistant-image-lightbox")
        .role(A11y::Dialog)
        .aria_label(SharedString::from(text(
            cx,
            "assistant.expandedImagePreview",
        )))
        .absolute()
        .inset_0()
        .occlude()
        .bg(overlay_bg)
        .p(px(tokens::ASSISTANT_IMAGE_PREVIEW_PADDING))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(tokens::SPACE_9XL))
        .on_click(move |_: &ClickEvent, _, cx| {
            close_image_preview(&close_bg, cx);
        })
        .on_key_down(
            move |event: &KeyDownEvent, _, cx| match event.keystroke.key.as_str() {
                "escape" => {
                    close_image_preview(&close_key, cx);
                    cx.stop_propagation();
                }
                "left" if total > 1 => {
                    step_image_preview(&nav_key, -1, cx);
                    cx.stop_propagation();
                }
                "right" if total > 1 => {
                    step_image_preview(&nav_key, 1, cx);
                    cx.stop_propagation();
                }
                _ => {}
            },
        )
        .child(
            div()
                .id("assistant-lightbox-close")
                .role(A11y::Button)
                .aria_label(SharedString::from(close_label.clone()))
                .keyboard_control(theme)
                .absolute()
                .top(px(tokens::SPACE_9XL))
                .right(px(tokens::SPACE_9XL))
                .size(px(tokens::CONTROL_HEIGHT_SM))
                .rounded(px(tokens::RADIUS_MD))
                .bg(theme.chrome)
                .border_1()
                .border_color(theme.border)
                .flex()
                .items_center()
                .justify_center()
                .control_states(theme.raised, false)
                .on_click(move |_: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    close_image_preview(&close_btn, cx);
                })
                .child(
                    svg()
                        .path("ph:x")
                        .size(px(tokens::ICON_SIZE_MD))
                        .text_color(theme.text),
                )
                .app_tooltip(SharedString::from(close_label), ""),
        )
        .when(total > 1, |el| {
            el.child(
                div()
                    .id("assistant-lightbox-prev")
                    .role(A11y::Button)
                    .aria_label(SharedString::from(prev_label.clone()))
                    .keyboard_control(theme)
                    .size(px(tokens::CONTROL_HEIGHT_SM))
                    .rounded(px(tokens::RADIUS_MD))
                    .bg(theme.chrome)
                    .border_1()
                    .border_color(theme.border)
                    .flex()
                    .items_center()
                    .justify_center()
                    .control_states(theme.raised, false)
                    .on_click(move |_: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        step_image_preview(&prev_owner, -1, cx);
                    })
                    .child(
                        svg()
                            .path("ph:caret-left")
                            .size(px(tokens::ICON_SIZE_MD))
                            .text_color(theme.text),
                    )
                    .app_tooltip(SharedString::from(prev_label), ""),
            )
        })
        .child(
            div()
                .id("assistant-lightbox-figure")
                .flex()
                .flex_col()
                .items_center()
                .gap(px(tokens::SPACE_3XL))
                .on_click(|_: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                })
                .child(
                    gpui::img(thumb)
                        .max_w(px(max_img_w))
                        .max_h(px(max_img_h))
                        .object_fit(gpui::ObjectFit::Contain),
                )
                .child(
                    div()
                        .text_size(crate::ui::font_px(cx, tokens::TEXT_SIZE_BODY_SM))
                        .text_color(overlay_fg)
                        .child(caption),
                ),
        )
        .when(total > 1, |el| {
            el.child(
                div()
                    .id("assistant-lightbox-next")
                    .role(A11y::Button)
                    .aria_label(SharedString::from(next_label.clone()))
                    .keyboard_control(theme)
                    .size(px(tokens::CONTROL_HEIGHT_SM))
                    .rounded(px(tokens::RADIUS_MD))
                    .bg(theme.chrome)
                    .border_1()
                    .border_color(theme.border)
                    .flex()
                    .items_center()
                    .justify_center()
                    .control_states(theme.raised, false)
                    .on_click(move |_: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        step_image_preview(&next_owner, 1, cx);
                    })
                    .child(
                        svg()
                            .path("ph:caret-right")
                            .size(px(tokens::ICON_SIZE_MD))
                            .text_color(theme.text),
                    )
                    .app_tooltip(SharedString::from(next_label), ""),
            )
        });

    Some(
        deferred(overlay)
            .with_priority(LIGHTBOX_PRIORITY)
            .into_any_element(),
    )
}
