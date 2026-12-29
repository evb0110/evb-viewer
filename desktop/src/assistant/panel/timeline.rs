//! Conversation transcript timeline, markdown rendering, copy, work groups,
//! live elapsed status, Stable error cards, and scroll-follow state machine
//! (`AssistantTimeline.vue` and `AssistantMessage.vue` parity).
use super::{Target, composer, picker, text, work};
use crate::ui::ControlStates as _;
use crate::{
    assistant::{
        chat::{Conversation, DocumentTab, Key, Message, Notice, Role, Status, WorkItem},
        providers::Retry,
        runtime::{self, Assistant, CopiedTarget},
    },
    shell::{
        catalog::Strings,
        settings::Settings,
        status::{Message as _, Voice},
        theme::{KeyboardControl, Theme},
    },
    ui::{IconButton, TooltipExt as _, tokens},
};
use gpui::{
    AnyElement, App, ClickEvent, Entity, FocusHandle, FontWeight, Hsla, KeyDownEvent, MouseButton,
    Role as A11y, ScrollEvent, ScrollHandle, SharedString, Window, div, point, prelude::*, px,
    relative, rgba, svg,
};
use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

/// Distance from the bottom edge (in px) within which scrolling re-arms follow mode.
pub(super) const END_BAND: f32 = 48.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ErrorAction {
    ChangeModel,
    Retry,
}

/// Classifies a `Notice` into a timeline error card (with Change model or Retry)
/// vs a neutral status notice (`assistant.interrupted`, `dialogs.agentAssistant.freshContext`).
pub(super) fn classify_error_notice(notice: &Notice, rendered: &str) -> Option<ErrorAction> {
    if let Notice::Localized { key, .. } = notice {
        if !key.starts_with("dialogs.agentAssistant.")
            || *key == "dialogs.agentAssistant.freshContext"
        {
            return None;
        }
        if matches!(
            *key,
            "dialogs.agentAssistant.nodeMissing"
                | "dialogs.agentAssistant.codexMissing"
                | "dialogs.agentAssistant.claudeMissing"
                | "dialogs.agentAssistant.piMissing"
                | "dialogs.agentAssistant.instanceUnavailable"
        ) {
            return Some(ErrorAction::ChangeModel);
        }
    }
    let lower = rendered.to_lowercase();
    if lower.contains("model_not_found")
        || lower.contains("no such file or directory")
        || lower.contains("not installed")
        || (lower.contains("model")
            && (lower.contains("not supported")
                || lower.contains("unavailable")
                || lower.contains("not found")
                || lower.contains("unknown")))
    {
        Some(ErrorAction::ChangeModel)
    } else {
        Some(ErrorAction::Retry)
    }
}

pub(super) fn error_is_active(
    conversation: &Conversation,
    waiting_on_check: bool,
    index: usize,
) -> bool {
    !conversation.busy()
        && !waiting_on_check
        && index + 1 == conversation.messages.len()
        && !conversation
            .work_items
            .iter()
            .any(|item| item.before_message > index)
}

#[derive(IntoElement)]
struct MessageCopyButton {
    owner: DocumentTab,
    index: usize,
    group_name: SharedString,
    icon: &'static str,
    label: String,
    copied: bool,
    theme: Theme,
}

impl RenderOnce for MessageCopyButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let index = self.index;
        let owner = self.owner;
        let focus_handle: FocusHandle = window
            .use_keyed_state(("assistant-copy-focus", index), cx, |_, cx| {
                cx.focus_handle().tab_stop(true)
            })
            .read(cx)
            .clone();
        let visible = self.copied || focus_handle.is_focused(window);
        div()
            .debug_selector(move || format!("assistant-copy-message-{index}"))
            .absolute()
            .bottom_0()
            .right_0()
            .when(!visible, |el| el.opacity(0.0))
            .group_hover(self.group_name, |s| s.opacity(1.0))
            .child(
                IconButton::new(("assistant-copy-message", index), self.icon, self.label)
                    .size(px(tokens::CONTROL_HEIGHT_XS))
                    .icon_size(px(tokens::ICON_SIZE_XS))
                    .radius(px(tokens::RADIUS_SM))
                    .icon_color(self.theme.muted)
                    .states(self.theme.raised)
                    .hover_fg(self.theme.text)
                    .focus_handle(focus_handle)
                    .on_click(move |_: &ClickEvent, _, cx| {
                        copy_message_at(&owner, index, cx);
                    }),
            )
    }
}

pub(super) fn retry_message(conversation: &Conversation, error_index: usize) -> Option<&Message> {
    let (error, earlier) = conversation.messages.split_last()?;
    if conversation.busy() || error_index != earlier.len() || error.notice.is_none() {
        return None;
    }
    let mut users = earlier
        .iter()
        .rev()
        .filter(|message| message.role == Role::User);
    let user = users.next()?;
    if !user.images.is_empty()
        || user.turn.is_some()
            && users
                .take_while(|message| message.turn == user.turn)
                .any(|message| !message.images.is_empty())
    {
        return None;
    }
    Some(user)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum FollowMode {
    #[default]
    Following,
    Released,
}

/// Stable's timeline scroll-follow state machine (`AssistantTimeline.vue`):
/// following keeps the live end in view; scrolling up off the end releases it;
/// returning within `END_BAND` or clicking `Scroll to end` re-arms it.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct ScrollFollowState {
    pub mode: FollowMode,
    pub last_scroll_top: f32,
    last_session_key: Option<String>,
    last_user_count: usize,
    last_content_signature: (usize, usize, usize),
}

impl ScrollFollowState {
    /// Updates follow state after a scroll change. Returns `true` when `mode` changed.
    pub(super) fn on_scroll(&mut self, scroll_top: f32, max_scroll_top: f32) -> bool {
        let prev = self.mode;
        let clamped_max = max_scroll_top.max(0.0);
        let clamped_top = scroll_top.clamp(0.0, clamped_max);
        let gap = (clamped_max - clamped_top).max(0.0);
        if clamped_top < self.last_scroll_top && gap > 1.0 {
            self.mode = FollowMode::Released;
        } else if gap < END_BAND {
            self.mode = FollowMode::Following;
        }
        self.last_scroll_top = clamped_top;
        self.mode != prev
    }

    /// Re-arms following when the user activates `Scroll to end`.
    pub(super) fn scroll_to_end(&mut self, max_scroll_top: f32) -> bool {
        let prev = self.mode;
        self.mode = FollowMode::Following;
        self.last_scroll_top = max_scroll_top.max(0.0);
        self.mode != prev
    }

    /// Reconciles follow state with the current conversation content.
    /// Returns `true` when the viewport should scroll to the bottom.
    pub(super) fn sync_content(
        &mut self,
        session_key: Option<&str>,
        user_count: usize,
        content_signature: (usize, usize, usize),
        max_scroll_top: f32,
    ) -> bool {
        let session_changed = self.last_session_key.as_deref() != session_key;
        if session_changed {
            self.last_session_key = session_key.map(str::to_owned);
            self.last_user_count = user_count;
            self.last_content_signature = content_signature;
            self.mode = FollowMode::Following;
            self.last_scroll_top = max_scroll_top.max(0.0);
            return true;
        }
        let sent_user = user_count > self.last_user_count;
        let grew = content_signature != self.last_content_signature;
        self.last_user_count = user_count;
        self.last_content_signature = content_signature;
        if sent_user {
            self.mode = FollowMode::Following;
            self.last_scroll_top = max_scroll_top.max(0.0);
            return true;
        }
        if grew && self.mode == FollowMode::Following {
            self.last_scroll_top = max_scroll_top.max(0.0);
            return true;
        }
        if self.mode == FollowMode::Following {
            self.last_scroll_top = max_scroll_top.max(0.0);
        }
        false
    }
}

struct CachedPageBlock {
    raw: Arc<str>,
    page_count: usize,
    labels: crate::page_labels::PageLabels,
    linked: SharedString,
}

const PHASE_HOLD: Duration = Duration::from_secs(1);

#[derive(Default)]
struct TimelineState {
    open_work_groups: HashSet<u64>,
    last_answer: Option<usize>,
    announcement: Option<(usize, SharedString)>,
    scroll_follow: ScrollFollowState,
    page_link_cache: HashMap<(usize, usize), CachedPageBlock>,
    /// Throttled active-turn phase `(turn, label_key, shown_since)` so rapid tool
    /// transitions never flash faster than ~1 s and model waits keep the last phase.
    active_phase: Option<(u64, &'static str, std::time::Instant)>,
}

impl TimelineState {
    fn sync_active_phase(
        &mut self,
        turn: Option<u64>,
        latest: Option<&'static str>,
        now: std::time::Instant,
    ) -> Option<&'static str> {
        let Some(turn) = turn else {
            self.active_phase = None;
            return None;
        };
        if self.active_phase.is_some_and(|(t, _, _)| t != turn) {
            self.active_phase = None;
        }
        let Some(next) = latest else {
            return self.active_phase.map(|(_, key, _)| key);
        };
        match self.active_phase {
            Some((_, current, _)) if current == next => Some(current),
            Some((_, current, since)) if now.saturating_duration_since(since) < PHASE_HOLD => {
                Some(current)
            }
            _ => {
                self.active_phase = Some((turn, next, now));
                Some(next)
            }
        }
    }
}

fn resolve_page_links(target: Option<&Rc<Target>>, cx: &App) -> Option<crate::ui::PageLinks> {
    let target = target?;
    let expected_document = target.owner.document?;
    let viewer = target.viewer.read(cx);
    let page_count = viewer.page_count();
    let current_doc = viewer.owner().map(|shared| shared.read(cx).key);
    if page_count == 0 || current_doc != Some(expected_document) {
        return None;
    }
    let labels = viewer.page_labels();
    let viewer_entity = target.viewer.clone();
    Some(crate::ui::PageLinks {
        target: crate::ui::PageTarget { page_count, labels },
        on_click: Arc::new(move |page, _, cx| {
            viewer_entity.update(cx, |viewer, cx| {
                viewer.follow_page_reference(expected_document, page, cx);
            });
        }),
    })
}

/// Only sealed blocks participate. A streaming tail retains its original Arc.
fn sync_page_link_cache(
    state: &mut TimelineState,
    conversation: Option<&Conversation>,
    target: Option<&crate::ui::PageTarget>,
) {
    if state.scroll_follow.last_session_key.as_deref()
        != conversation.map(Conversation::session_key)
    {
        state.page_link_cache.clear();
    }
    let (Some(conversation), Some(target)) = (conversation, target) else {
        return;
    };
    for (index, message) in conversation.messages.iter().enumerate() {
        if message.role != Role::Assistant {
            continue;
        }
        for (block_index, raw) in message.committed_blocks().iter().enumerate() {
            let key = (index, block_index);
            if state.page_link_cache.get(&key).is_some_and(|entry| {
                Arc::ptr_eq(&entry.raw, raw)
                    && entry.page_count == target.page_count
                    && entry.labels.same_as(&target.labels)
            }) {
                continue;
            }
            let linked = match crate::ui::linkify_page_references(raw, target) {
                std::borrow::Cow::Borrowed(_) => SharedString::from(Arc::clone(raw)),
                std::borrow::Cow::Owned(text) => SharedString::from(text),
            };
            state.page_link_cache.insert(
                key,
                CachedPageBlock {
                    raw: Arc::clone(raw),
                    page_count: target.page_count,
                    labels: target.labels.clone(),
                    linked,
                },
            );
        }
    }
}

#[derive(Debug, PartialEq)]
pub(super) enum TimelineRow<'a> {
    Work {
        id: u64,
        turn: u64,
        items: Vec<&'a WorkItem>,
    },
    Message {
        index: usize,
        message: &'a Message,
    },
}

pub(super) fn build_timeline_rows(conversation: &Conversation) -> Vec<TimelineRow<'_>> {
    let mut rows: Vec<TimelineRow<'_>> = Vec::new();
    let msg_len = conversation.messages.len();
    for msg_index in 0..=msg_len {
        for item in conversation.work_items.iter().filter(|item| {
            if msg_index == msg_len {
                item.before_message >= msg_len
            } else {
                item.before_message == msg_index
            }
        }) {
            if let Some(TimelineRow::Work { turn, items, .. }) = rows.last_mut()
                && *turn == item.turn
            {
                items.push(item);
            } else {
                rows.push(TimelineRow::Work {
                    id: item.id,
                    turn: item.turn,
                    items: vec![item],
                });
            }
        }
        if let Some(message) = conversation.messages.get(msg_index) {
            rows.push(TimelineRow::Message {
                index: msg_index,
                message,
            });
        }
    }
    rows
}

#[cfg(test)]
pub(super) fn busy_status_text(status: &Status, tool: Option<&str>, cx: &App) -> String {
    if matches!(status, Status::Stopping) {
        return text(cx, "assistant.stopping");
    }
    let mut working = text(cx, "assistant.working");
    if let Some(tool) = tool {
        working = format!("{working} · {tool}");
    }
    working
}

#[cfg(test)]
pub(super) fn working_status_text(status: &Status, elapsed_secs: u64, strings: &Strings) -> String {
    if matches!(status, Status::Stopping) {
        return strings.text("assistant.stopping").to_owned();
    }
    strings
        .text("assistant.workingFor")
        .replace("{seconds}", &elapsed_secs.to_string())
}

fn retry_text(retry: &Retry, strings: &Strings) -> String {
    let text = match retry.status {
        Some(status) => strings
            .text("assistant.retryingStatus")
            .replace("{status}", &status.to_string()),
        None => strings.text("assistant.retryingConnection").to_owned(),
    };
    text.replace("{attempt}", &retry.attempt.to_string())
        .replace("{max}", &retry.max.to_string())
}

pub(super) fn copy_transcript_text(
    owner: &DocumentTab,
    target: CopiedTarget,
    content: String,
    cx: &mut App,
) {
    cx.write_to_clipboard(gpui::ClipboardItem::new_string(content));
    if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(owner) {
        panel.copied = Some(target);
    }
    cx.refresh_windows();
}

/// Lazily reads message text from `Assistant.chats` on click so rendering never
/// clones full message bodies into closures on every frame.
pub(super) fn copy_message_at(owner: &DocumentTab, index: usize, cx: &mut App) {
    let Some(instance) = runtime::selected_for(owner, cx) else {
        return;
    };
    let key = Key {
        instance,
        owner: owner.clone(),
    };
    let strings = cx.global::<Settings>().active.strings.clone();
    let content = cx
        .global::<Assistant>()
        .chats
        .as_ref()
        .and_then(|chats| chats.get(&key))
        .and_then(|conversation| conversation.messages.get(index))
        .map(|message| {
            message
                .notice
                .as_ref()
                .map_or_else(|| message.text.clone(), |notice| notice.render(&strings))
        });
    if let Some(content) = content {
        copy_transcript_text(
            owner,
            CopiedTarget::Message(key.instance, index),
            content,
            cx,
        );
    }
}

pub(super) fn render_markdown(
    owner: &DocumentTab,
    instance: &str,
    message_index: usize,
    body: &str,
    copied: Option<&CopiedTarget>,
    cx: &App,
) -> AnyElement {
    render_markdown_block(
        owner,
        instance,
        message_index,
        0,
        SharedString::from(body.to_owned()),
        copied,
        None,
        cx,
    )
}

fn is_message_copied(copied: Option<&CopiedTarget>, instance: &str, message_index: usize) -> bool {
    matches!(
        copied,
        Some(CopiedTarget::Message(inst, msg)) if inst == instance && *msg == message_index
    )
}

fn copied_code_block(
    copied: Option<&CopiedTarget>,
    instance: &str,
    message_index: usize,
    block_index: usize,
) -> Option<usize> {
    match copied {
        Some(CopiedTarget::Code(inst, msg, frag, block))
            if inst == instance && *msg == message_index && *frag == block_index =>
        {
            Some(*block)
        }
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn render_markdown_block(
    owner: &DocumentTab,
    instance: &str,
    message_index: usize,
    block_index: usize,
    body: SharedString,
    copied: Option<&CopiedTarget>,
    page_links: Option<crate::ui::PageLinks>,
    cx: &App,
) -> AnyElement {
    let copied_block = copied_code_block(copied, instance, message_index, block_index);
    let copy_owner = owner.clone();
    let copy_instance = instance.to_owned();
    let on_copy: crate::ui::CodeCopyHandler = std::sync::Arc::new(move |block_key, code, cx| {
        copy_transcript_text(
            &copy_owner,
            CopiedTarget::Code(copy_instance.clone(), message_index, block_index, block_key),
            code,
            cx,
        );
    });
    let labels = crate::ui::MarkdownLabels {
        copy_code: text(cx, "assistant.copyCode").into(),
        copied_code: text(cx, "assistant.copyMessageCopied").into(),
    };
    crate::ui::markdown(
        (
            "assistant-markdown",
            message_index.wrapping_mul(1024).wrapping_add(block_index),
        ),
        body,
        labels,
        copied_block,
        Some(on_copy),
        page_links,
        cx,
    )
    .into_any_element()
}

/// Renders an assistant message using its sealed `Arc<str>` blocks + active tail
/// so streamed deltas and repaints never copy earlier paragraphs. Finished
/// blocks reuse cached page-reference links; the active streaming tail stays raw.
#[allow(clippy::too_many_arguments)]
fn render_assistant_message(
    owner: &DocumentTab,
    instance: &str,
    message_index: usize,
    message: &Message,
    copied: Option<&CopiedTarget>,
    timeline_state: &Entity<TimelineState>,
    page_links: Option<crate::ui::PageLinks>,
    cx: &App,
) -> AnyElement {
    let committed = message.committed_blocks();
    let tail = message.streaming_tail();
    let state = timeline_state.read(cx);
    let committed_body = |block_idx: usize, block: &Arc<str>| -> SharedString {
        if page_links.is_some()
            && let Some(entry) = state.page_link_cache.get(&(message_index, block_idx))
            && Arc::ptr_eq(&entry.raw, block)
        {
            return entry.linked.clone();
        }
        SharedString::from(Arc::clone(block))
    };

    let total = committed.len() + usize::from(tail.is_some());
    if total <= 1 {
        if let Some(block) = committed.first() {
            return render_markdown_block(
                owner,
                instance,
                message_index,
                0,
                committed_body(0, block),
                copied,
                page_links,
                cx,
            );
        }
        let slice = tail.unwrap_or_else(|| Arc::from(""));
        return render_markdown_block(
            owner,
            instance,
            message_index,
            0,
            SharedString::from(slice),
            copied,
            None,
            cx,
        );
    }
    let mut stack = div().flex().flex_col().gap(px(tokens::SPACE_7XL)).min_w_0();
    for (block_idx, block) in committed.iter().enumerate() {
        stack = stack.child(render_markdown_block(
            owner,
            instance,
            message_index,
            block_idx,
            committed_body(block_idx, block),
            copied,
            page_links.clone(),
            cx,
        ));
    }
    if let Some(tail) = tail {
        stack = stack.child(render_markdown_block(
            owner,
            instance,
            message_index,
            committed.len(),
            SharedString::from(tail),
            copied,
            None,
            cx,
        ));
    }
    stack.into_any_element()
}

fn active_turn_status_parts(
    status: &Status,
    elapsed_secs: u64,
    retry: Option<&Retry>,
    phase_key: Option<&'static str>,
    strings: &Strings,
) -> (String, Option<String>) {
    if let Some(retry) = retry.filter(|_| !matches!(status, Status::Stopping)) {
        return (retry_text(retry, strings), None);
    }
    if matches!(status, Status::Stopping) {
        return (strings.text("assistant.stopping").to_owned(), None);
    }
    let label = strings
        .text(phase_key.unwrap_or("assistant.working"))
        .to_owned();
    (label, Some(format!("{elapsed_secs}s")))
}

fn sync_timeline_timer(
    owner: &DocumentTab,
    conversation_key: Option<&Key>,
    busy: bool,
    cx: &mut App,
) {
    let needs_start = cx
        .global_mut::<Assistant>()
        .panels
        .get_mut(owner)
        .is_some_and(|panel| {
            let active = busy && panel.open;
            panel.timer_rendered = active;
            panel.timer_key = active.then(|| conversation_key.cloned()).flatten();
            if !active {
                panel.timer_task = None;
                false
            } else {
                panel.timer_task.is_none()
            }
        });
    if needs_start {
        let timer_owner = owner.clone();
        let task = cx.spawn(async move |cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let keep = cx.update(|cx| {
                    let keep = cx.try_global::<Assistant>().is_some_and(|assistant| {
                        let Some(panel) = assistant.panels.get(&timer_owner) else {
                            return false;
                        };
                        let conv_busy = panel.timer_key.as_ref().is_some_and(|key| {
                            assistant
                                .chats
                                .as_ref()
                                .and_then(|c| c.get(key))
                                .is_some_and(Conversation::busy)
                        });
                        panel.open && panel.timer_rendered && conv_busy
                    });
                    if cx.has_global::<Assistant>()
                        && let Some(panel) =
                            cx.global_mut::<Assistant>().panels.get_mut(&timer_owner)
                    {
                        if keep {
                            panel.timer_rendered = false;
                        } else {
                            panel.timer_rendered = false;
                            panel.timer_key = None;
                            panel.timer_task = None;
                        }
                    }
                    if keep {
                        cx.refresh_windows();
                    }
                    keep
                });
                if !keep {
                    break;
                }
            }
        });
        if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(owner) {
            panel.timer_task = Some(task);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_timeline(
    owner: &DocumentTab,
    target: Option<Rc<Target>>,
    conversation_key: Option<&Key>,
    has_document: bool,
    file_name: Option<&str>,
    scroll: &ScrollHandle,
    panel_copied: Option<&CopiedTarget>,
    presets: Option<AnyElement>,
    strings: &Strings,
    theme: Theme,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let state_key = SharedString::from(format!(
        "assistant-timeline-{}-{}",
        owner.tab,
        owner.document.unwrap_or(0)
    ));
    let timeline_state = window.use_keyed_state(state_key, cx, |_, _| TimelineState::default());

    let (busy, session_key, user_count, content_signature) = {
        let conversation = conversation_key.and_then(|key| {
            cx.global::<Assistant>()
                .chats
                .as_ref()
                .and_then(|chats| chats.get(key))
        });
        match conversation {
            Some(c) => (
                c.busy(),
                Some(c.session_key().to_owned()),
                c.messages.iter().filter(|m| m.role == Role::User).count(),
                (
                    c.messages.len(),
                    c.messages.last().map_or(0, |m| m.text.len()),
                    c.work_items.len(),
                ),
            ),
            None => (false, None, 0, (0, 0, 0)),
        }
    };

    sync_timeline_timer(owner, conversation_key, busy, cx);
    let page_links = resolve_page_links(target.as_ref(), cx);
    let max_scroll_top = f32::from(scroll.max_offset().y).max(0.0);
    let should_scroll_to_bottom = timeline_state.update(cx, |state, cx| {
        let conversation =
            conversation_key.and_then(|key| cx.global::<Assistant>().chats.as_ref()?.get(key));
        sync_page_link_cache(
            state,
            conversation,
            page_links.as_ref().map(|links| &links.target),
        );
        let active_turn = conversation
            .filter(|c| c.busy())
            .and_then(Conversation::active_turn);
        let latest_phase = active_turn.and_then(|turn| {
            let items: Vec<&WorkItem> = conversation?
                .work_items
                .iter()
                .filter(|item| item.turn == turn)
                .collect();
            work::active_phase_key(&items)
        });
        state.sync_active_phase(active_turn, latest_phase, std::time::Instant::now());
        let answer = conversation.and_then(|c| c.completed_answer);
        if state.scroll_follow.last_session_key != session_key || !window.is_a11y_active() {
            state.announcement = None;
        } else if answer != state.last_answer {
            state.announcement = answer.and_then(|index| {
                let message = conversation?.messages.get(index)?;
                Some((
                    index,
                    format!(
                        "{}: {}",
                        strings.text("assistant.roleAssistant"),
                        message.text
                    )
                    .into(),
                ))
            });
        }
        state.last_answer = answer;
        state.scroll_follow.sync_content(
            session_key.as_deref(),
            user_count,
            content_signature,
            max_scroll_top,
        )
    });
    if should_scroll_to_bottom {
        scroll.scroll_to_bottom();
    }

    let conversation = conversation_key.and_then(|key| {
        cx.global::<Assistant>()
            .chats
            .as_ref()
            .and_then(|chats| chats.get(key))
    });
    let instance = conversation_key.map_or("", |key| key.instance.as_str());
    render_timeline_contents(
        owner,
        instance,
        target,
        has_document,
        file_name,
        conversation,
        scroll,
        panel_copied,
        presets,
        &timeline_state,
        page_links,
        strings,
        theme,
        cx,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_timeline_contents(
    owner: &DocumentTab,
    instance: &str,
    target: Option<Rc<Target>>,
    has_document: bool,
    file_name: Option<&str>,
    conversation: Option<&Conversation>,
    scroll: &ScrollHandle,
    panel_copied: Option<&CopiedTarget>,
    presets: Option<AnyElement>,
    timeline_state: &Entity<TimelineState>,
    page_links: Option<crate::ui::PageLinks>,
    strings: &Strings,
    theme: Theme,
    cx: &App,
) -> AnyElement {
    let dark = cx
        .try_global::<Settings>()
        .is_some_and(|settings| settings.active.dark);
    let palette = crate::ui::contrast::palette(dark);
    let user_bg: Hsla = rgba(palette.bg_muted).into();
    let waiting_on_check = cx
        .global::<Assistant>()
        .panels
        .get(owner)
        .is_some_and(|p| p.pending_send.is_some());
    let follow_mode = timeline_state.read(cx).scroll_follow.mode;
    let open_work_groups = timeline_state.read(cx).open_work_groups.clone();
    let active_phase_key = timeline_state.read(cx).active_phase.map(|(_, key, _)| key);

    let scrollbar_gutter = tokens::SPACE_15XL;
    let mut content = div()
        .flex()
        .flex_col()
        .flex_none()
        .w_full()
        .min_w_0()
        .h_auto()
        .min_h_full()
        .pl(px(tokens::SPACE_9XL))
        .pr(px(tokens::SPACE_9XL + scrollbar_gutter))
        .py(px(tokens::SPACE_12XL));

    let has_content = conversation.is_some_and(|c| {
        !c.messages.is_empty() || !c.work_items.is_empty() || !c.queued().is_empty() || c.busy()
    });

    if !has_content {
        let (title, body) = if has_document {
            (
                strings.text("assistant.emptyDocumentTitle").to_owned(),
                match file_name.filter(|name| !name.is_empty()) {
                    Some(name) => strings
                        .text("assistant.emptyDocumentDescriptionNamed")
                        .replace("{name}", name),
                    None => strings
                        .text("assistant.emptyDocumentDescription")
                        .to_owned(),
                },
            )
        } else {
            (
                strings.text("assistant.emptyWorkspaceTitle").to_owned(),
                strings
                    .text("assistant.emptyWorkspaceDescription")
                    .to_owned(),
            )
        };
        content = content.child(
            div()
                .id("assistant-empty-state")
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(tokens::SPACE_3XL))
                .py(px(tokens::SPACE_16XL))
                .text_center()
                .child(
                    div()
                        .font_family(crate::ui::display_font(cx))
                        .text_size(px(tokens::TEXT_SIZE_TITLE_LG))
                        .font_weight(FontWeight::NORMAL)
                        .text_color(theme.text)
                        .whitespace_normal()
                        .child(title),
                )
                .child(
                    div()
                        .mb(px(tokens::SPACE_3XL))
                        .text_size(px(tokens::TEXT_SIZE_BODY))
                        .line_height(px(
                            (tokens::TEXT_SIZE_BODY * tokens::LINE_HEIGHT_TEXT).round()
                        ))
                        .text_color(theme.muted)
                        .whitespace_normal()
                        .child(body),
                )
                .when_some(presets, |el, presets| el.child(presets)),
        );
    } else if let Some(conversation) = conversation {
        let active_turn = conversation
            .busy()
            .then(|| conversation.active_turn())
            .flatten();
        let active_items: Vec<&WorkItem> = active_turn
            .map(|turn| {
                conversation
                    .work_items
                    .iter()
                    .filter(|item| item.turn == turn)
                    .collect()
            })
            .unwrap_or_default();
        let phase_key = active_phase_key.or_else(|| work::active_phase_key(&active_items));
        let rows = build_timeline_rows(conversation);
        let active_turn_first_row = active_turn.and_then(|turn| {
            rows.iter().position(|row| match row {
                TimelineRow::Work { turn: t, .. } => *t == turn,
                TimelineRow::Message { message, .. } => {
                    message.role != Role::User && message.turn == Some(turn)
                }
            })
        });
        let render_active_busy = |cx: &App| {
            let group_id = active_items.first().map_or(0, |item| item.id);
            let is_open = !active_items.is_empty() && open_work_groups.contains(&group_id);
            let toggle_state = timeline_state.clone();
            let (label, elapsed) = active_turn_status_parts(
                &conversation.status,
                conversation.elapsed_turn_seconds(),
                conversation.retry.as_ref(),
                phase_key,
                strings,
            );
            work::render_active_turn_work(
                owner,
                instance,
                group_id,
                label,
                elapsed,
                &active_items,
                is_open,
                move |next, _, cx| {
                    toggle_state.update(cx, |state, cx| {
                        if next {
                            state.open_work_groups.insert(group_id);
                        } else {
                            state.open_work_groups.remove(&group_id);
                        }
                        cx.notify();
                    });
                },
                panel_copied,
                strings,
                theme,
                cx,
            )
        };

        let settlements = work::write_settlements(&conversation.work_items);
        for (row_index, row) in rows.iter().enumerate() {
            if conversation.busy() && active_turn_first_row == Some(row_index) {
                content = content.child(render_active_busy(cx));
            }
            match row {
                TimelineRow::Work { id, turn, items } => {
                    if active_turn == Some(*turn) {
                        continue;
                    }
                    let group_id = *id;
                    let is_open = open_work_groups.contains(&group_id);
                    let toggle_state = timeline_state.clone();
                    content = content.child(work::render_work_group(
                        owner,
                        instance,
                        group_id,
                        items,
                        conversation.turn_outcomes.get(turn).copied(),
                        &settlements,
                        is_open,
                        move |next, _, cx| {
                            toggle_state.update(cx, |state, cx| {
                                if next {
                                    state.open_work_groups.insert(group_id);
                                } else {
                                    state.open_work_groups.remove(&group_id);
                                }
                                cx.notify();
                            });
                        },
                        panel_copied,
                        strings,
                        theme,
                        cx,
                    ));
                }
                TimelineRow::Message { index, message } => {
                    let index = *index;
                    if message.role == Role::Notice {
                        let rendered = message
                            .notice
                            .as_ref()
                            .map_or_else(|| message.text.clone(), |notice| notice.render(strings));
                        if let Some(action) = message
                            .notice
                            .as_ref()
                            .and_then(|notice| classify_error_notice(notice, &rendered))
                        {
                            if !error_is_active(conversation, waiting_on_check, index) {
                                content = content.child(
                                    div()
                                        .id(("assistant-notice", index))
                                        .debug_selector(move || format!("assistant-notice-{index}"))
                                        .role(A11y::Status)
                                        .aria_label(SharedString::from(rendered.clone()))
                                        .pb(px(tokens::SPACE_9XL))
                                        .min_w_0()
                                        .truncate()
                                        .text_color(theme.muted)
                                        .text_size(px(tokens::TEXT_SIZE_KICKER))
                                        .child(rendered.clone())
                                        .app_tooltip(SharedString::from(rendered), ""),
                                );
                                continue;
                            }
                            let (btn_label, btn_icon) = match action {
                                ErrorAction::ChangeModel => (
                                    strings.text("assistant.changeModel").to_owned(),
                                    "ph:caret-up-down",
                                ),
                                ErrorAction::Retry => (
                                    strings.text("assistant.turnRetry").to_owned(),
                                    "ph:arrow-counter-clockwise",
                                ),
                            };
                            let act_owner = owner.clone();
                            let act_target = target.clone();
                            let key_owner = owner.clone();
                            let key_target = target.clone();
                            let show_action = action == ErrorAction::ChangeModel
                                || (target.is_some()
                                    && retry_message(conversation, index).is_some());
                            content = content.child(
                                div()
                                    .id(("assistant-error", index))
                                    .debug_selector(move || format!("assistant-error-{index}"))
                                    .role(A11y::Alert)
                                    .aria_label(SharedString::from(rendered.clone()))
                                    .mb(px(tokens::SPACE_12XL))
                                    .pl(px(tokens::SPACE_9XL))
                                    .py(px(tokens::SPACE_XS))
                                    .border_l_2()
                                    .border_color(theme.error)
                                    .flex()
                                    .flex_col()
                                    .gap(px(tokens::SPACE_LG))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(px(tokens::TEXT_SIZE_BODY_SM))
                                            .text_color(theme.text)
                                            .whitespace_normal()
                                            .child(rendered),
                                    )
                                    .when(show_action, |card| {
                                        card.child(
                                            div().flex().items_center().child(
                                                div()
                                                    .id(("assistant-error-action", index))
                                                    .role(A11y::Button)
                                                    .aria_label(SharedString::from(
                                                        btn_label.clone(),
                                                    ))
                                                    .keyboard_control(theme)
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(tokens::SPACE_SM))
                                                    .px(px(tokens::SPACE_3XL))
                                                    .h(px(tokens::CONTROL_HEIGHT_XS))
                                                    .rounded(px(tokens::RADIUS_SM))
                                                    .border_1()
                                                    .border_color(theme.border)
                                                    .bg(theme.overlay)
                                                    .text_size(px(tokens::TEXT_SIZE_KICKER))
                                                    .text_color(theme.text)
                                                    .control_states(theme.raised, false)
                                                    .on_click(move |_: &ClickEvent, window, cx| {
                                                        match action {
                                                            ErrorAction::ChangeModel => {
                                                                picker::open_picker(
                                                                    &act_owner, window, cx,
                                                                );
                                                            }
                                                            ErrorAction::Retry => {
                                                                if let Some(t) = act_target.as_ref()
                                                                {
                                                                    composer::retry_last(
                                                                        t, index, window, cx,
                                                                    );
                                                                }
                                                            }
                                                        }
                                                    })
                                                    .on_key_down(
                                                        move |event: &KeyDownEvent, window, cx| {
                                                            if matches!(
                                                                event.keystroke.key.as_str(),
                                                                "enter" | "space"
                                                            ) && !event
                                                                .keystroke
                                                                .modifiers
                                                                .modified()
                                                            {
                                                                match action {
                                                                    ErrorAction::ChangeModel => {
                                                                        picker::open_picker(
                                                                            &key_owner, window, cx,
                                                                        );
                                                                    }
                                                                    ErrorAction::Retry => {
                                                                        if let Some(t) =
                                                                            key_target.as_ref()
                                                                        {
                                                                            composer::retry_last(
                                                                                t, index, window,
                                                                                cx,
                                                                            );
                                                                        }
                                                                    }
                                                                }
                                                                cx.stop_propagation();
                                                            }
                                                        },
                                                    )
                                                    .child(
                                                        svg()
                                                            .path(btn_icon)
                                                            .size(px(tokens::ICON_SIZE_XS))
                                                            .flex_none()
                                                            .text_color(theme.muted),
                                                    )
                                                    .child(btn_label),
                                            ),
                                        )
                                    }),
                            );
                        } else {
                            content = content.child(
                                div()
                                    .id(("assistant-notice", index))
                                    .debug_selector(move || format!("assistant-notice-{index}"))
                                    .role(A11y::Status)
                                    .aria_label(SharedString::from(rendered.clone()))
                                    .py(px(tokens::SPACE_3XL))
                                    .text_color(theme.muted)
                                    .text_size(px(tokens::TEXT_SIZE_KICKER))
                                    .whitespace_normal()
                                    .child(rendered),
                            );
                        }
                        continue;
                    }

                    let is_user = message.role == Role::User;
                    let role_label = if is_user {
                        strings.text("assistant.roleUser")
                    } else {
                        strings.text("assistant.roleAssistant")
                    };
                    let notice_body = message.notice.as_ref().map(|n| n.render(strings));
                    let has_text = notice_body
                        .as_deref()
                        .map_or_else(|| !message.text.trim().is_empty(), |t| !t.trim().is_empty());
                    let images = message.images.join(", ");
                    // Avoid copying the entire streaming answer into an accessibility string on every delta.
                    let spoken: SharedString = if !message.finalized && !is_user {
                        SharedString::from(role_label.to_owned())
                    } else {
                        let body_ref = notice_body.as_deref().unwrap_or(&message.text);
                        let mut label = format!("{role_label}: {body_ref}");
                        if !images.is_empty() {
                            label = format!(
                                "{label} · {}: {images}",
                                strings.text("assistant.imageAttachments")
                            );
                        }
                        SharedString::from(label)
                    };
                    let can_copy = message.finalized && has_text;
                    let is_copied = is_message_copied(panel_copied, instance, index);
                    let copy_icon = if is_copied { "ph:check" } else { "ph:copy" };
                    let copy_label = if is_copied {
                        strings.text("assistant.copyMessageCopied").to_owned()
                    } else {
                        strings.text("assistant.copyMessage").to_owned()
                    };
                    let copy_owner = owner.clone();

                    let msg_group = SharedString::from(format!("assistant-msg-{index}"));
                    let mut article = div()
                        .id(("assistant-message", index))
                        .debug_selector(move || format!("assistant-message-{index}"))
                        .group(msg_group.clone())
                        .relative()
                        .role(A11y::ListItem)
                        .aria_label(spoken)
                        .flex()
                        .flex_col()
                        .w_full()
                        .min_w_0()
                        .pb(px(tokens::CONTROL_HEIGHT_XS));

                    if is_user {
                        if has_text || !message.images.is_empty() {
                            let mut bubble = div()
                                .debug_selector(move || format!("assistant-user-bubble-{index}"))
                                .w_full()
                                .min_w_0()
                                .px(px(tokens::SPACE_9XL))
                                .py(px(tokens::SPACE_3XL))
                                .rounded(px(tokens::ASSISTANT_CARD_RADIUS))
                                .border_1()
                                .border_color(theme.border)
                                .bg(user_bg)
                                .flex()
                                .flex_col()
                                .gap(px(tokens::SPACE_SM));
                            if !message.images.is_empty() {
                                bubble = bubble.child(
                                    div().flex().flex_wrap().gap(px(tokens::SPACE_LG)).children(
                                        message.images.iter().map(|name| {
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(tokens::SPACE_SM))
                                                .max_w_full()
                                                .px(px(tokens::SPACE_LG))
                                                .py(px(2.0))
                                                .rounded(px(tokens::RADIUS_SM))
                                                .border_1()
                                                .border_color(theme.border)
                                                .bg(theme.overlay)
                                                .text_size(px(tokens::TEXT_SIZE_KICKER))
                                                .text_color(theme.muted)
                                                .child(
                                                    svg()
                                                        .path("ph:image")
                                                        .size(px(12.0))
                                                        .flex_none()
                                                        .text_color(theme.muted),
                                                )
                                                .child(
                                                    div().min_w_0().truncate().child(name.clone()),
                                                )
                                        }),
                                    ),
                                );
                            }
                            if has_text {
                                let shared: SharedString = match notice_body {
                                    Some(rendered) => SharedString::from(rendered),
                                    None => SharedString::from(message.shared_text()),
                                };
                                bubble = bubble.child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .text_color(theme.text)
                                        .text_size(px(tokens::TEXT_SIZE_BODY))
                                        .line_height(relative(tokens::LINE_HEIGHT_BODY))
                                        .whitespace_normal()
                                        .child(shared),
                                );
                            }
                            article = article.child(bubble);
                        }
                    } else {
                        if !images.is_empty() {
                            article = article.child(
                                div()
                                    .mb(px(tokens::SPACE_SM))
                                    .text_size(px(tokens::TEXT_SIZE_KICKER))
                                    .text_color(theme.muted)
                                    .whitespace_normal()
                                    .child(images),
                            );
                        }
                        article = article.child(
                            div()
                                .debug_selector(move || format!("assistant-message-body-{index}"))
                                .w_full()
                                .min_w_0()
                                .child(render_assistant_message(
                                    owner,
                                    instance,
                                    index,
                                    message,
                                    panel_copied,
                                    timeline_state,
                                    page_links.clone(),
                                    cx,
                                )),
                        );
                    }

                    if can_copy {
                        article = article.child(MessageCopyButton {
                            owner: copy_owner,
                            index,
                            group_name: msg_group,
                            icon: copy_icon,
                            label: copy_label,
                            copied: is_copied,
                            theme,
                        });
                    }

                    content = content.child(article);
                }
            }
        }

        if conversation.busy() && active_turn_first_row.is_none() {
            content = content.child(render_active_busy(cx));
        }
    }

    let on_scroll_handle = scroll.clone();
    let on_scroll_state = timeline_state.clone();
    let viewport = div()
        .id("assistant-messages")
        .role(A11y::Log)
        .aria_label(SharedString::from(
            strings.text("assistant.conversation").to_owned(),
        ))
        .size_full()
        .flex()
        .flex_col()
        .overflow_y_scroll()
        .track_scroll(scroll)
        .on_scroll(move |_: &ScrollEvent, _, cx| {
            let max_y = f32::from(on_scroll_handle.max_offset().y).max(0.0);
            let scroll_top = (-f32::from(on_scroll_handle.offset().y)).clamp(0.0, max_y);
            on_scroll_state.update(cx, |state, cx| {
                if state.scroll_follow.on_scroll(scroll_top, max_y) {
                    cx.notify();
                }
            });
        })
        .child(content);

    let scroll_to_end_pill = (follow_mode == FollowMode::Released).then(|| {
        let scroll_label = strings.text("assistant.scrollToEnd").to_owned();
        let click_scroll = scroll.clone();
        let click_state = timeline_state.clone();
        let key_scroll = scroll.clone();
        let key_state = timeline_state.clone();
        let jump = |handle: &ScrollHandle, state: &Entity<TimelineState>, cx: &mut App| {
            let max_y = f32::from(handle.max_offset().y).max(0.0);
            let current_x = handle.offset().x;
            handle.set_offset(point(current_x, px(-max_y)));
            handle.scroll_to_bottom();
            state.update(cx, |s, cx| {
                s.scroll_follow.scroll_to_end(max_y);
                cx.notify();
            });
        };
        div()
            .absolute()
            .bottom(px(tokens::SPACE_3XL))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .id("assistant-scroll-to-end")
                    .debug_selector(|| "assistant-scroll-to-end".to_owned())
                    .role(A11y::Button)
                    .aria_label(SharedString::from(scroll_label.clone()))
                    .keyboard_control(theme)
                    .flex()
                    .items_center()
                    .gap(px(tokens::SPACE_SM))
                    .h(px(tokens::CONTROL_HEIGHT_XS))
                    .px(px(tokens::SPACE_9XL))
                    .rounded(px(tokens::RADIUS_FULL))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.elevated)
                    .text_color(theme.text)
                    .text_size(px(tokens::TEXT_SIZE_KICKER))
                    .shadow_sm()
                    .control_states(theme.raised, false)
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(move |_: &ClickEvent, _, cx| {
                        jump(&click_scroll, &click_state, cx);
                    })
                    .on_key_down(move |event: &KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space")
                            && !event.keystroke.modifiers.modified()
                        {
                            cx.stop_propagation();
                            jump(&key_scroll, &key_state, cx);
                        }
                    })
                    .child(
                        svg()
                            .path("ph:caret-down")
                            .size(px(tokens::ICON_SIZE_XS))
                            .flex_none()
                            .text_color(theme.muted),
                    )
                    .child(scroll_label),
            )
    });

    crate::ui::vertical_scrollbar(
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(viewport)
            .children(
                timeline_state
                    .read(cx)
                    .announcement
                    .clone()
                    .map(|(index, text)| {
                        div()
                            .id(("assistant-reply-status", index))
                            .absolute()
                            .top_0()
                            .left_0()
                            .size(px(1.))
                            .overflow_hidden()
                            .opacity(0.)
                            .message(Voice::Status, text)
                    }),
            )
            .children(scroll_to_end_pill),
        scroll,
    )
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        assistant::{
            chat::{Chats, Environment, Notice, WorkItemKind, WorkItemStatus},
            providers::Driver,
            scope::Scopes,
            secrets,
            shell_environment::ShellEnvironment,
        },
        shell::catalog::LANGUAGES,
        viewport::{Options, TabSeed, Viewer},
    };
    use futures::channel::mpsc;
    use gpui::{Context, Modifiers, Render, TestAppContext, VisualTestContext, size};
    use std::sync::Arc;

    fn test_message(role: Role, text: &str, notice: Option<Notice>) -> Message {
        Message::for_test(role, text, notice, Some(1))
    }

    #[test]
    fn scroll_follow_state_transitions_match_stable_end_band_rules() {
        let mut state = ScrollFollowState::default();
        assert_eq!(state.mode, FollowMode::Following);

        // Initial session attaches and scrolls to bottom.
        assert!(state.sync_content(Some("session-1"), 1, (1, 5, 0), 400.0));
        assert_eq!(state.mode, FollowMode::Following);
        assert_eq!(state.last_scroll_top, 400.0);

        // Scrolling up off the end releases follow mode.
        assert!(state.on_scroll(260.0, 400.0));
        assert_eq!(state.mode, FollowMode::Released);

        // Streaming growth while released does not hijack scroll position.
        assert!(!state.sync_content(Some("session-1"), 1, (2, 120, 0), 520.0));
        assert_eq!(state.mode, FollowMode::Released);

        // Scrolling down but still outside END_BAND (48 px) stays released.
        assert!(!state.on_scroll(450.0, 520.0));
        assert_eq!(state.mode, FollowMode::Released);

        // Scrolling within END_BAND re-arms following.
        assert!(state.on_scroll(480.0, 520.0));
        assert_eq!(state.mode, FollowMode::Following);

        // Scrolling up again releases; Scroll to end button re-arms immediately.
        assert!(state.on_scroll(100.0, 520.0));
        assert_eq!(state.mode, FollowMode::Released);
        assert!(state.scroll_to_end(520.0));
        assert_eq!(state.mode, FollowMode::Following);
        assert_eq!(state.last_scroll_top, 520.0);

        // Sending a new user message while released re-arms following.
        assert!(state.on_scroll(120.0, 520.0));
        assert_eq!(state.mode, FollowMode::Released);
        assert!(state.sync_content(Some("session-1"), 2, (3, 12, 0), 540.0));
        assert_eq!(state.mode, FollowMode::Following);

        // Switching to a new chat session resets to following.
        assert!(state.on_scroll(100.0, 540.0));
        assert_eq!(state.mode, FollowMode::Released);
        assert!(state.sync_content(Some("session-2"), 0, (0, 0, 0), 0.0));
        assert_eq!(state.mode, FollowMode::Following);
    }

    #[test]
    fn fresh_context_and_interrupted_are_non_error_notices_while_errors_render_as_alerts() {
        let fresh = Notice::new(
            "dialogs.agentAssistant.freshContext",
            &[("provider", "Codex")],
        );
        let interrupted = Notice::new("assistant.interrupted", &[]);
        let failed = Notice::ProviderError("rate limit".into());
        let missing = Notice::new("dialogs.agentAssistant.codexMissing", &[]);

        assert_eq!(classify_error_notice(&fresh, "fresh"), None);
        assert_eq!(classify_error_notice(&interrupted, "Interrupted"), None);
        assert_eq!(
            classify_error_notice(&failed, "rate limit"),
            Some(ErrorAction::Retry)
        );
        assert_eq!(
            classify_error_notice(&missing, "missing"),
            Some(ErrorAction::ChangeModel)
        );
    }

    #[test]
    fn working_status_and_fresh_context_render_in_all_nine_locales() {
        assert_eq!(LANGUAGES.len(), 9);
        for (index, (code, _)) in LANGUAGES.iter().enumerate() {
            let strings = Strings::new(index);
            let working = working_status_text(&Status::Streaming, 12, &strings);
            assert_ne!(working, "assistant.workingFor", "{code}");
            assert!(working.contains("12"), "{code}: {working}");
            let stopping = working_status_text(&Status::Stopping, 12, &strings);
            assert_ne!(stopping, "assistant.stopping", "{code}");
            assert_ne!(stopping, working, "{code}");
            for status in [None, Some(529)] {
                let retry = Retry {
                    attempt: 3,
                    max: 10,
                    status,
                };
                let shown = retry_text(&retry, &strings);
                assert!(shown.contains("3/10"), "{code}: {shown}");
                assert_eq!(shown.contains("529"), status.is_some(), "{code}: {shown}");
            }
            let scroll_end = strings.text("assistant.scrollToEnd");
            assert_ne!(scroll_end, "assistant.scrollToEnd", "{code}");
            let fresh = Notice::new(
                "dialogs.agentAssistant.freshContext",
                &[("provider", "Codex")],
            )
            .render(&strings);
            assert_ne!(fresh, "dialogs.agentAssistant.freshContext", "{code}");
            assert!(fresh.contains("Codex"), "{code}: {fresh}");
        }
    }

    #[test]
    fn build_timeline_rows_groups_consecutive_same_turn_work_items_chronologically() {
        let dir = tempfile::tempdir().unwrap();
        let env = Arc::new(Environment {
            secrets: secrets::Store::open(dir.path(), secrets::system()),
            profile: Some(dir.path().to_path_buf()),
            cwd: dir.path().to_path_buf(),
            shell: Arc::new(ShellEnvironment::new(Vec::new())),
            server_url: Box::new(|| Err("unused".into())),
        });
        let (send, _recv) = mpsc::unbounded();
        let mut chats = Chats::new(Scopes::default(), env, send);
        let key = Key {
            instance: "codex".into(),
            owner: DocumentTab {
                tab: "rows".into(),
                document: Some(1),
            },
        };
        let convo = chats.open_for_test(&key, Driver::Codex);
        convo.messages = vec![
            test_message(Role::User, "Find chapter 2", None),
            test_message(Role::Assistant, "Checking pages...", None),
            test_message(Role::Assistant, "Found on page 12.", None),
        ];
        convo.work_items = vec![
            WorkItem {
                id: 1,
                turn: 1,
                before_message: 1,
                kind: WorkItemKind::Tool,
                status: WorkItemStatus::Completed,
                call: None,
                tool_name: Some("evb_workspace_snapshot".into()),
                action: None,
                target: None,
                dry_run: false,
                detail: None,
                text: String::new(),
            },
            WorkItem {
                id: 2,
                turn: 1,
                before_message: 1,
                kind: WorkItemKind::Tool,
                status: WorkItemStatus::Completed,
                call: None,
                tool_name: Some("evb_search_document".into()),
                action: None,
                target: None,
                dry_run: false,
                detail: None,
                text: String::new(),
            },
            WorkItem {
                id: 3,
                turn: 1,
                before_message: 2,
                kind: WorkItemKind::Tool,
                status: WorkItemStatus::Completed,
                call: None,
                tool_name: Some("evb_go_to_page".into()),
                action: None,
                target: None,
                dry_run: false,
                detail: None,
                text: String::new(),
            },
        ];
        let rows = build_timeline_rows(convo);
        assert_eq!(rows.len(), 5);
        assert!(matches!(rows[0], TimelineRow::Message { index: 0, .. }));
        assert!(matches!(
            &rows[1],
            TimelineRow::Work { id: 1, turn: 1, items } if items.len() == 2
        ));
        assert!(matches!(rows[2], TimelineRow::Message { index: 1, .. }));
        assert!(matches!(
            &rows[3],
            TimelineRow::Work { id: 3, turn: 1, items } if items.len() == 1
        ));
        assert!(matches!(rows[4], TimelineRow::Message { index: 2, .. }));
    }

    struct TimelineHarness {
        owner: DocumentTab,
        key: Key,
        scroll: ScrollHandle,
        force_released: bool,
    }

    impl Render for TimelineHarness {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let strings = cx.global::<Settings>().active.strings.clone();
            let theme = Theme::new(cx.global::<Settings>().active.dark);
            let copied = cx
                .global::<Assistant>()
                .panels
                .get(&self.owner)
                .and_then(|p| p.copied.clone());
            let element = render_timeline(
                &self.owner,
                None,
                Some(&self.key),
                true,
                Some("sample.pdf"),
                &self.scroll,
                copied.as_ref(),
                None,
                &strings,
                theme,
                window,
                cx,
            );
            if self.force_released {
                let state_key = SharedString::from(format!(
                    "assistant-timeline-{}-{}",
                    self.owner.tab,
                    self.owner.document.unwrap_or(0)
                ));
                let timeline_state =
                    window.use_keyed_state(state_key, cx, |_, _| TimelineState::default());
                timeline_state.update(cx, |s, _| {
                    s.scroll_follow.mode = FollowMode::Released;
                });
                self.force_released = false;
            }
            div().size_full().flex().flex_col().child(element)
        }
    }

    fn install_test_chat(
        owner: &DocumentTab,
        messages: Vec<Message>,
        work_items: Vec<WorkItem>,
        cx: &mut App,
    ) -> (Key, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let env = Arc::new(Environment {
            secrets: secrets::Store::open(&path, secrets::system()),
            profile: Some(path.clone()),
            cwd: path,
            shell: Arc::new(ShellEnvironment::new(Vec::new())),
            server_url: Box::new(|| Err("unused".into())),
        });
        let (send, _recv) = mpsc::unbounded();
        let mut chats = Chats::new(Scopes::default(), env, send);
        let key = Key {
            instance: "codex".into(),
            owner: owner.clone(),
        };
        let conversation = chats.open_for_test(&key, Driver::Codex);
        conversation.messages = messages;
        conversation.work_items = work_items;
        conversation.status = Status::Idle;
        conversation.turn_started_at = None;
        let assistant = cx.global_mut::<Assistant>();
        assistant.selected = Some("codex".into());
        assistant.chats = Some(chats);
        (key, dir)
    }

    #[gpui::test]
    fn long_assistant_messages_and_errors_leave_the_composer_visible_at_960_by_600(
        cx: &mut TestAppContext,
    ) {
        use crate::workspace::{
            document::SharedDocument,
            session::{self, Session},
            window::{self, Seed},
        };

        cx.executor().allow_parking();
        let profile = tempfile::tempdir().unwrap();
        let path = profile.path().join("generated.pdf");
        std::fs::write(&path, crate::whiteboard::build_blank_pdf(1)).unwrap();
        let options = Options {
            pilot: false,
            file: None,
            tile: 512,
            log: None,
            cycles: None,
            script: Vec::new(),
            pause: Duration::ZERO,
            edits: None,
            memory: None,
        };
        cx.update(|cx| {
            crate::field::install(cx);
            cx.set_global(Settings::load(None));
            use crate::shell::settings::PreferenceEdit;
            Settings::set_preference(PreferenceEdit::AssistantPanelEnabled(true), cx);
            Settings::set_preference(PreferenceEdit::AssistantWidth(400.0), cx);
            crate::ui::install(cx);
            crate::application::install_test_workspace(cx);
            let recent = crate::workspace::recent::Recent::load(None, false).unwrap();
            session::install(None, None, recent, options.clone(), (960., 600.), cx);
            crate::shell::install(cx);
            runtime::install_with(Some(profile.path().to_path_buf()), true, Vec::new(), cx);
            let opened = cx.global::<Session>().readers.inert_pdf(
                path.clone(),
                crate::layout::PageBox {
                    view_box: [0., 0., 612., 792.],
                    rotation: 0,
                    user_unit: 1.,
                },
            );
            let revision = crate::engine::file_revision(&path).unwrap();
            let mut edits = crate::pilot_edit::PilotEdit::new(path.clone(), None);
            edits.import(vec![], &revision).unwrap();
            let mut seed = Seed::opened(Ok(opened));
            seed.tab.shared =
                Some(cx.new(|cx| SharedDocument::new(path, revision, Some(edits), cx)));
            window::open(options, vec![seed], None, cx);
        });
        cx.run_until_parked();
        let handle = cx.read(|cx| session::workspaces(cx)[0]);
        let mut visual = VisualTestContext::from_window(handle.window(), cx);
        visual.simulate_resize(size(px(960.), px(600.)));
        let long = "A long diagnostic message with ordinary wrapping words. ".repeat(120);
        let (owner, key, _chat_profile) = handle
            .update(&mut visual, |workspace, window, cx| {
                let tab = workspace.agent_tabs().0.unwrap().clone();
                let viewer = workspace.active_viewer().unwrap().clone();
                let owner = DocumentTab::of(tab, viewer.read(cx), cx);
                super::super::ensure(&owner, cx);
                super::super::set_open(&owner, Some(&viewer), true, window, cx);
                let (key, chat_profile) = install_test_chat(
                    &owner,
                    vec![test_message(Role::User, "Question", None)],
                    Vec::new(),
                    cx,
                );
                (owner, key, chat_profile)
            })
            .unwrap();

        let assert_visible = |visual: &mut VisualTestContext| {
            let viewport = visual.update(|window, _| window.viewport_size());
            visual.refresh().unwrap();
            visual.run_until_parked();
            let bottom = visual.debug_bounds("status-bar").expect("status bar").top();
            for name in [
                "assistant-composer-input",
                "assistant-model-picker-trigger",
                "assistant-send",
            ] {
                let bounds = visual.debug_bounds(name).expect(name);
                assert!(
                    bounds.size.height > px(0.)
                        && bounds.top() >= px(0.)
                        && bounds.bottom() <= bottom + px(1.)
                        && bounds.left() >= px(0.)
                        && bounds.right() <= viewport.width,
                    "{name} outside the window: {bounds:?}"
                );
            }
        };
        assert_visible(&mut visual);

        for message in [
            test_message(Role::Assistant, &long, None),
            test_message(
                Role::Notice,
                &long,
                Some(Notice::ProviderError(long.clone())),
            ),
        ] {
            visual.update(|_, cx| {
                cx.global_mut::<Assistant>()
                    .chats
                    .as_mut()
                    .unwrap()
                    .open_for_test(&key, Driver::Codex)
                    .messages = vec![test_message(Role::User, "Question", None), message];
                cx.refresh_windows();
            });
            assert_visible(&mut visual);
            let scroll = visual.read(|cx| cx.global::<Assistant>().panels[&owner].scroll.clone());
            assert!(
                scroll.max_offset().y > px(0.),
                "long transcript must scroll"
            );
        }

        visual.update(|_, cx| {
            cx.global_mut::<Assistant>()
                .panels
                .get_mut(&owner)
                .unwrap()
                .error = Some(long);
            cx.refresh_windows();
        });
        assert_visible(&mut visual);
        let error = visual.debug_bounds("assistant-composer-error").unwrap();
        assert!(error.bottom() <= px(600.), "{error:?}");
        assert!(
            error.size.height < px(200.),
            "unbounded composer error: {error:?}"
        );

        visual.update(|_, cx| {
            cx.global_mut::<Assistant>()
                .panels
                .get_mut(&owner)
                .unwrap()
                .error = None;
            cx.refresh_windows();
        });
        visual.simulate_scale_factor_change(2.0);
        for height in [350., 320., 300.] {
            visual.simulate_resize(size(px(480.), px(height)));
            assert_visible(&mut visual);
            let scroll = visual.read(|cx| cx.global::<Assistant>().panels[&owner].scroll.clone());
            if height >= 320. {
                assert!(
                    scroll.bounds().size.height > px(0.),
                    "no conversation at 480x{height}"
                );
            }
        }
    }

    #[gpui::test]
    fn retry_is_available_only_for_the_latest_failed_question_without_images(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            runtime::install_with(None, false, Vec::new(), cx);
            let owner = DocumentTab {
                tab: "retry".into(),
                document: Some(1),
            };
            let failure = || {
                test_message(
                    Role::Notice,
                    "Timeout",
                    Some(Notice::ProviderError("Timeout".into())),
                )
            };
            let question = |text, turn| Message::for_test(Role::User, text, None, Some(turn));
            let mut image_question = question("Describe this", 2);
            image_question.images.push("figure.png".into());
            let (key, _dir) = install_test_chat(
                &owner,
                vec![
                    question("Old question", 1),
                    failure(),
                    image_question,
                    failure(),
                    question("Newest question", 3),
                    failure(),
                ],
                Vec::new(),
                cx,
            );
            let chats = cx.global_mut::<Assistant>().chats.as_mut().unwrap();
            let chat = chats.open_for_test(&key, Driver::Codex);
            assert_eq!(retry_message(chat, 1), None);
            assert_eq!(
                retry_message(chat, 5).map(|m| m.text.as_str()),
                Some("Newest question")
            );
            chat.messages.truncate(4);
            assert_eq!(retry_message(chat, 3), None);
        });
    }

    #[gpui::test]
    fn icon_only_copy_button_copies_lazily_without_shifting_bounds(cx: &mut TestAppContext) {
        let owner = DocumentTab {
            tab: "tab-copy-ui".into(),
            document: Some(7),
        };
        let (key, _dir) = cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            runtime::install_with(None, false, Vec::new(), cx);
            super::super::ensure(&owner, cx);
            install_test_chat(
                &owner,
                vec![
                    test_message(Role::User, "Summarize page 1", None),
                    test_message(Role::Assistant, "Page 1 introduces the study.", None),
                    test_message(
                        Role::Notice,
                        "Fresh context",
                        Some(Notice::new(
                            "dialogs.agentAssistant.freshContext",
                            &[("provider", "Codex")],
                        )),
                    ),
                    test_message(
                        Role::Notice,
                        "Provider error",
                        Some(Notice::new(
                            "dialogs.agentAssistant.providerReported",
                            &[("provider", "Codex"), ("detail", "timeout")],
                        )),
                    ),
                ],
                vec![WorkItem {
                    id: 1,
                    turn: 1,
                    before_message: 1,
                    kind: WorkItemKind::Tool,
                    status: WorkItemStatus::Completed,
                    call: None,
                    tool_name: Some("evb_read_document_pages".into()),
                    action: None,
                    target: None,
                    dry_run: false,
                    detail: Some("pages 1-2".into()),
                    text: String::new(),
                }],
                cx,
            )
        });
        let harness_owner = owner.clone();
        let handle = cx.open_window(size(px(380.), px(440.)), |_, _| TimelineHarness {
            owner: harness_owner,
            key,
            scroll: ScrollHandle::new(),
            force_released: false,
        });
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.refresh().unwrap();
        cx.run_until_parked();

        // User bubble, freshContext status notice, and error alert card all render.
        assert!(cx.debug_bounds("assistant-user-bubble-0").is_some());
        assert!(cx.debug_bounds("assistant-notice-2").is_some());
        assert!(cx.debug_bounds("assistant-error-3").is_some());

        let copy_before = cx
            .debug_bounds("assistant-copy-message-1")
            .expect("assistant message copy button should render");
        assert!(
            (f32::from(copy_before.size.width) - tokens::CONTROL_HEIGHT_XS).abs() <= 0.5
                && (f32::from(copy_before.size.height) - tokens::CONTROL_HEIGHT_XS).abs() <= 0.5,
            "copy button should be fixed icon-only square, got {copy_before:?}"
        );

        // Clicking reads text lazily from Assistant.chats, writes clipboard, and updates panel.copied.
        cx.simulate_click(copy_before.center(), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert_eq!(
                cx.read_from_clipboard().and_then(|c| c.text()),
                Some("Page 1 introduces the study.".into())
            );
            assert_eq!(
                cx.global::<Assistant>().panels[&owner].copied,
                Some(CopiedTarget::Message("codex".into(), 1))
            );
            window.draw(cx).clear(cx);
        });

        let copy_after = cx
            .debug_bounds("assistant-copy-message-1")
            .expect("copy button should remain rendered after toggle");
        assert_eq!(
            copy_after, copy_before,
            "toggling ph:copy <-> ph:check must not shift layout"
        );

        // Copying a message or code block stays scoped to its provider and markdown fragment.
        let msg_copied = CopiedTarget::Message("codex".into(), 1);
        assert!(is_message_copied(Some(&msg_copied), "codex", 1));
        assert!(!is_message_copied(Some(&msg_copied), "claude", 1));
        let frag0 = CopiedTarget::Code("codex".into(), 1, 0, 0);
        assert_eq!(copied_code_block(Some(&frag0), "codex", 1, 0), Some(0));
        assert_eq!(copied_code_block(Some(&frag0), "codex", 1, 1), None);
        assert_eq!(copied_code_block(Some(&frag0), "claude", 1, 0), None);
    }

    #[gpui::test]
    fn new_chat_clears_panel_copied_state(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let options = Options {
            pilot: false,
            file: None,
            tile: 512,
            log: None,
            cycles: None,
            script: Vec::new(),
            pause: Duration::ZERO,
            edits: None,
            memory: None,
        };
        let viewer_options = options.clone();
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            let recent = crate::workspace::recent::Recent::load(None, false).unwrap();
            crate::workspace::session::install(None, None, recent, options, (800., 600.), cx);
            runtime::install_with(Some(dir.path().to_path_buf()), true, Vec::new(), cx);
        });

        struct ViewerHost {
            viewer: Entity<Viewer>,
        }
        impl Render for ViewerHost {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full()
            }
        }

        let (host, visual) = cx.add_window_view(move |window, cx| {
            let viewer = cx.new(|cx| {
                Viewer::tab(
                    viewer_options,
                    TabSeed {
                        tab_id: Some("tab-new-chat".into()),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            ViewerHost { viewer }
        });

        visual.update(|_, cx| {
            let viewer = host.read(cx).viewer.clone();
            let owner = DocumentTab {
                tab: "tab-new-chat".into(),
                document: None,
            };
            super::super::ensure(&owner, cx);
            copy_transcript_text(
                &owner,
                CopiedTarget::Message("codex".into(), 0),
                "Old reply".into(),
                cx,
            );
            assert_eq!(
                cx.global::<Assistant>().panels[&owner].copied,
                Some(CopiedTarget::Message("codex".into(), 0))
            );
            let target = super::super::Target {
                owner: owner.clone(),
                viewer,
            };
            super::super::header::new_chat(&target, cx);
            assert_eq!(
                cx.global::<Assistant>().panels[&owner].copied,
                None,
                "New Chat must clear panel.copied so Copied never leaks onto another message"
            );
        });
    }

    #[gpui::test]
    fn scroll_to_end_pill_renders_when_released_and_rearms_follow_on_click(
        cx: &mut TestAppContext,
    ) {
        let owner = DocumentTab {
            tab: "tab-scroll-pill".into(),
            document: Some(9),
        };
        let (key, _dir) = cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            runtime::install_with(None, false, Vec::new(), cx);
            super::super::ensure(&owner, cx);
            install_test_chat(
                &owner,
                vec![
                    test_message(Role::User, "Hello", None),
                    test_message(Role::Assistant, "Reply text", None),
                ],
                Vec::new(),
                cx,
            )
        });
        let harness_owner = owner.clone();
        let handle = cx.open_window(size(px(380.), px(440.)), |_, _| TimelineHarness {
            owner: harness_owner,
            key,
            scroll: ScrollHandle::new(),
            force_released: true,
        });
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.refresh().unwrap();
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let pill = cx
            .debug_bounds("assistant-scroll-to-end")
            .expect("Scroll to end pill should render when follow mode is released");
        cx.simulate_click(pill.center(), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            cx.debug_bounds("assistant-scroll-to-end").is_none(),
            "clicking Scroll to end must re-arm following and hide the pill"
        );
    }

    #[gpui::test]
    fn overflowing_timeline_paints_visible_scrollbar_thumb(cx: &mut TestAppContext) {
        let owner = DocumentTab {
            tab: "tab-scrollbar".into(),
            document: Some(10),
        };
        let messages: Vec<Message> = (0..12)
            .map(|i| {
                test_message(
                    if i % 2 == 0 {
                        Role::User
                    } else {
                        Role::Assistant
                    },
                    &format!("Line {i} with enough content to overflow the assistant timeline viewport cleanly."),
                    None,
                )
            })
            .collect();
        let (key, _dir) = cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            runtime::install_with(None, false, Vec::new(), cx);
            super::super::ensure(&owner, cx);
            install_test_chat(&owner, messages, Vec::new(), cx)
        });
        let harness_owner = owner.clone();
        let scroll_ref = ScrollHandle::new();
        let scroll_check = scroll_ref.clone();
        let handle = cx.open_window(size(px(360.), px(220.)), move |_, _| TimelineHarness {
            owner: harness_owner,
            key,
            scroll: scroll_ref,
            force_released: false,
        });
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.refresh().unwrap();
        cx.run_until_parked();
        cx.update(|window, cx| {
            _ = window.draw(cx);
        });
        cx.update(|window, cx| {
            _ = window.draw(cx);
            let max_y = scroll_check.max_offset().y;
            assert!(
                max_y > px(0.),
                "timeline must overflow vertically for scrollbar test, got max_y={max_y:?}"
            );
            let thumb: Hsla = rgba(tokens::LIGHT.scrollbar_thumb).into();
            let has_thumb = window
                .painted_quads()
                .iter()
                .any(|quad| quad.background == gpui::solid_background(thumb));
            assert!(
                has_thumb,
                "overflowing assistant timeline must paint a visible scrollbar thumb (max_y={max_y:?}, quads={})",
                window.painted_quads().len()
            );
        });
    }

    #[gpui::test]
    fn page_references_in_assistant_replies_use_page_labels_cache_and_leave_streaming_untouched(
        cx: &mut TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let pdf_path = dir.path().join("guide.pdf");
        std::fs::write(&pdf_path, crate::whiteboard::build_blank_pdf(1)).unwrap();
        let revision = crate::engine::file_revision(&pdf_path).unwrap();
        let options = Options {
            pilot: false,
            file: None,
            tile: 512,
            log: None,
            cycles: None,
            script: Vec::new(),
            pause: Duration::ZERO,
            edits: None,
            memory: None,
        };
        let viewer_options = options.clone();
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            crate::application::install_test_workspace(cx);
            let recent = crate::workspace::recent::Recent::load(None, false).unwrap();
            crate::workspace::session::install(None, None, recent, options, (800., 600.), cx);
            runtime::install_with(Some(dir.path().to_path_buf()), false, Vec::new(), cx);
        });
        let page_box = crate::layout::PageBox {
            view_box: [0., 0., 612., 792.],
            rotation: 0,
            user_unit: 1.,
        };
        let opened = cx.update(|cx| {
            cx.global::<crate::workspace::session::Session>()
                .readers
                .inert_pdf_pages(pdf_path.clone(), vec![page_box; 10])
        });

        struct PageRefHarness {
            owner: DocumentTab,
            target: Rc<Target>,
            key: Key,
            scroll: ScrollHandle,
            cached: Option<SharedString>,
        }
        impl Render for PageRefHarness {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let strings = cx.global::<Settings>().active.strings.clone();
                let theme = Theme::new(cx.global::<Settings>().active.dark);
                let element = render_timeline(
                    &self.owner,
                    Some(self.target.clone()),
                    Some(&self.key),
                    true,
                    Some("guide.pdf"),
                    &self.scroll,
                    None,
                    None,
                    &strings,
                    theme,
                    window,
                    cx,
                );
                let key = SharedString::from(format!(
                    "assistant-timeline-{}-{}",
                    self.owner.tab,
                    self.owner.document.unwrap_or(0)
                ));
                let state = window.use_keyed_state(key, cx, |_, _| TimelineState::default());
                self.cached = state
                    .read(cx)
                    .page_link_cache
                    .get(&(0, 0))
                    .map(|entry| entry.linked.clone());
                div().size_full().flex().flex_col().child(element)
            }
        }

        let (host, visual) = cx.add_window_view(move |window, cx| {
            let shared = cx.new(|cx| {
                crate::workspace::document::SharedDocument::new(
                    pdf_path.clone(),
                    revision,
                    None,
                    cx,
                )
            });
            let viewer = cx.new(|cx| {
                Viewer::tab(
                    viewer_options,
                    TabSeed {
                        tab_id: Some("tab-page-ref".into()),
                        initial: Some(Ok(opened)),
                        shared: Some(shared),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            let owner = DocumentTab {
                tab: "tab-page-ref".into(),
                document: None,
            };
            super::super::ensure(&owner, cx);
            let (key, _chat_dir) = install_test_chat(&owner, Vec::new(), Vec::new(), cx);
            let _ = _chat_dir;
            PageRefHarness {
                owner: owner.clone(),
                target: Rc::new(Target { owner, viewer }),
                key,
                scroll: ScrollHandle::new(),
                cached: None,
            }
        });
        visual.run_until_parked();
        visual.simulate_accessibility_activation();

        // Install printed labels i..iv (physical 1..4) and 1..6 (physical 5..10), and a
        // streaming assistant message whose first paragraph is not finished yet.
        let (viewer, owner, key, _chat_dir) = visual.update(|_, cx| {
            let viewer = host.read(cx).target.viewer.clone();
            let labels = crate::page_labels::PageLabels::from_ranges(
                &[
                    crate::history::metadata::LabelRange {
                        start_page: 1,
                        style: Some("r".into()),
                        prefix: String::new(),
                        start_number: 1,
                    },
                    crate::history::metadata::LabelRange {
                        start_page: 5,
                        style: Some("D".into()),
                        prefix: String::new(),
                        start_number: 1,
                    },
                ],
                10,
            );
            viewer.update(cx, |v, _| v.set_page_labels_for_test(labels));
            assert_eq!(viewer.read(cx).page_count(), 10);
            assert_eq!(viewer.read(cx).agent_tab(cx).current_page, Some(1));
            let owner = DocumentTab::of("tab-page-ref".into(), viewer.read(cx), cx);
            assert!(owner.document.is_some());
            super::super::ensure(&owner, cx);
            let streaming = Message::streaming(None, "See page 2".into(), false, Some(1));
            let (key, chat_dir) = install_test_chat(&owner, vec![streaming], Vec::new(), cx);
            host.update(cx, |harness, cx| {
                harness.owner = owner.clone();
                harness.target = Rc::new(Target {
                    owner: owner.clone(),
                    viewer: viewer.clone(),
                });
                harness.key = key.clone();
                cx.notify();
            });
            (viewer, owner, key, chat_dir)
        });

        let inspect_links = |visual: &mut VisualTestContext| {
            visual.update(|window, cx| {
                window.draw(cx).clear(cx);
                let labels = crate::ui::a11y_nodes(window)
                    .values()
                    .filter(|node| node["aria"]["role"] == "Link")
                    .map(|node| {
                        node["aria"]["label"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned()
                    })
                    .collect::<Vec<_>>();
                let scale = window.scale_factor();
                let underlines = window
                    .painted_underlines()
                    .into_iter()
                    .map(|underline| underline.bounds.map(|value| px(value.0 / scale)))
                    .collect::<Vec<_>>();
                (labels, underlines)
            })
        };

        // 1. Streaming tail stays completely untouched (no Role::Link yet).
        assert!(
            inspect_links(visual).0.is_empty(),
            "streaming tail must not be rewritten into page links"
        );

        // 2. Finish paragraph 1 (blank line) while paragraph 2 is still streaming.
        visual.update(|_, cx| {
            let chats = cx.global_mut::<Assistant>().chats.as_mut().unwrap();
            let conv = chats.open_for_test(&key, Driver::Codex);
            conv.messages[0].append_delta(" and more\n\nStill streaming page 3");
            cx.refresh_windows();
        });
        let (links, underlines) = inspect_links(visual);
        assert_eq!(
            links,
            vec!["page 2"],
            "only the finished paragraph must link; streaming tail 'page 3' stays plain"
        );
        assert_eq!(
            underlines.len(),
            1,
            "expected one page link underline: {underlines:?}"
        );
        let page_2_point = gpui::point(underlines[0].center().x, underlines[0].top() - px(4.));

        let before = visual.update(|_, cx| host.read(cx).cached.clone().unwrap());

        // Streaming another delta into paragraph 2 and redrawing must reuse the exact cached pointer.
        visual.update(|_, cx| {
            let chats = cx.global_mut::<Assistant>().chats.as_mut().unwrap();
            let conv = chats.open_for_test(&key, Driver::Codex);
            conv.messages[0].append_delta("...");
            cx.refresh_windows();
        });
        let _ = inspect_links(visual);
        visual.update(|_, cx| {
            let after = host.read(cx).cached.as_ref().unwrap();
            assert_eq!(
                before.as_ptr(),
                after.as_ptr(),
                "repaint should reuse the linked paragraph"
            );
        });

        // 3. Clicking "page 2" jumps to physical page 6 (printed page label "2"), not physical 2.
        visual.simulate_click(page_2_point, Modifiers::none());
        visual.run_until_parked();
        visual.update(|_, cx| {
            assert_eq!(
                viewer.read(cx).agent_tab(cx).current_page,
                Some(6),
                "clicking 'page 2' must follow printed page label '2' (physical page 6)"
            );
            let doc_key = owner.document.unwrap();
            assert!(!viewer.update(cx, |v, cx| v.follow_page_reference(999_999, 1, cx)));
            assert!(!viewer.update(cx, |v, cx| v.follow_page_reference(doc_key, 99, cx)));
            assert_eq!(viewer.read(cx).agent_tab(cx).current_page, Some(6));
        });
    }
    #[gpui::test]
    fn screen_reader_announces_only_completed_answers(cx: &mut TestAppContext) {
        let owner = DocumentTab {
            tab: "tab-spoken-answers".into(),
            document: Some(11),
        };
        let (key, _dir) = cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            runtime::install_with(None, false, Vec::new(), cx);
            super::super::ensure(&owner, cx);
            install_test_chat(
                &owner,
                vec![
                    test_message(Role::User, "Earlier question", None),
                    test_message(Role::Assistant, "Earlier finalized history.", None),
                ],
                Vec::new(),
                cx,
            )
        });
        let harness_owner = owner.clone();
        let key_ref = key.clone();
        let handle = cx.open_window(size(px(380.), px(440.)), move |_, _| TimelineHarness {
            owner: harness_owner,
            key: key_ref,
            scroll: ScrollHandle::new(),
            force_released: false,
        });
        let mut visual = VisualTestContext::from_window(handle.into(), cx);
        visual.simulate_accessibility_activation();
        let draw_nodes = |visual: &mut VisualTestContext| {
            visual.refresh().unwrap();
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.draw(cx).clear(cx);
                crate::ui::a11y_nodes(window)
            })
        };

        use crate::assistant::{chat::Tagged, providers::Event};
        let spoken = |visual: &mut VisualTestContext| {
            draw_nodes(visual)
                .values()
                .filter(|n| n["aria"]["role"] == "Status")
                .filter_map(|n| n["aria"]["value"].as_str())
                .collect::<Vec<_>>()
                .join(" ")
        };
        let send = |visual: &mut VisualTestContext, event| {
            visual.update(|_, cx| {
                assert!(
                    cx.global_mut::<Assistant>()
                        .chats
                        .as_mut()
                        .unwrap()
                        .apply(Tagged {
                            key: key.clone(),
                            generation: 0,
                            event: Ok(event)
                        })
                );
            });
        };
        assert!(!spoken(&mut visual).contains("Earlier finalized history."));
        send(
            &mut visual,
            Event::Delta {
                item_id: None,
                text: "Partial answer".into(),
            },
        );
        assert!(!spoken(&mut visual).contains("Partial answer"));
        send(&mut visual, Event::Interrupted);
        assert!(!spoken(&mut visual).contains("Partial answer"));
        send(
            &mut visual,
            Event::Message {
                item_id: Some("last".into()),
                text: "Completed answer".into(),
            },
        );
        assert!(!spoken(&mut visual).contains("Completed answer"));
        send(&mut visual, Event::Done);
        assert!(spoken(&mut visual).contains("Completed answer"));
    }

    #[test]
    fn retry_after_commentary_splits_groups_but_settles_earlier_group_heading() {
        use crate::assistant::chat::{WorkItem, WorkItemKind, WorkItemStatus};
        use crate::assistant::providers::action_target;
        use serde_json::json;

        let dir = tempfile::tempdir().unwrap();
        let env = Arc::new(Environment {
            secrets: secrets::Store::open(dir.path(), Box::new(secrets::double::Memory::new())),
            profile: Some(dir.path().to_path_buf()),
            cwd: dir.path().to_path_buf(),
            shell: Arc::new(ShellEnvironment::new(Vec::new())),
            server_url: Box::new(|| Err("unused".into())),
        });
        let (send, _recv) = mpsc::unbounded();
        let mut chats = Chats::new(Scopes::default(), env, send);
        let key = Key {
            instance: "codex".into(),
            owner: DocumentTab {
                tab: "retry-split".into(),
                document: Some(1),
            },
        };
        let save_target = action_target("file.save", &json!({"id": "file.save", "tabId": "t1"}));
        let del_target = action_target(
            "page_ops.delete_selected",
            &json!({"id": "page_ops.delete_selected", "tabId": "t1"}),
        );

        let conversation = chats.open_for_test(&key, Driver::Codex);
        conversation.messages = vec![
            test_message(Role::User, "Save it", None),
            test_message(Role::Assistant, "I'll try again.", None),
            test_message(Role::Assistant, "Saved.", None),
            test_message(Role::User, "Delete selected page", None),
            test_message(Role::Assistant, "Trying again on page 2.", None),
            test_message(Role::Assistant, "Done.", None),
        ];
        conversation.work_items = vec![
            WorkItem {
                id: 1,
                turn: 1,
                before_message: 1,
                kind: WorkItemKind::Tool,
                status: WorkItemStatus::Failed,
                tool_name: Some("evb_run_action".into()),
                action: Some("file.save".into()),
                target: save_target.clone(),
                dry_run: false,
                call: Some("s1".into()),
                detail: None,
                text: String::new(),
            },
            WorkItem {
                id: 2,
                turn: 1,
                before_message: 2,
                kind: WorkItemKind::Tool,
                status: WorkItemStatus::Completed,
                tool_name: Some("evb_run_action".into()),
                action: Some("file.save".into()),
                target: save_target,
                dry_run: false,
                call: Some("s2".into()),
                detail: None,
                text: String::new(),
            },
            WorkItem {
                id: 3,
                turn: 2,
                before_message: 4,
                kind: WorkItemKind::Tool,
                status: WorkItemStatus::Failed,
                tool_name: Some("evb_run_action".into()),
                action: Some("page_ops.delete_selected".into()),
                target: del_target.clone(),
                dry_run: false,
                call: Some("d0".into()),
                detail: None,
                text: String::new(),
            },
            WorkItem {
                id: 4,
                turn: 2,
                before_message: 5,
                kind: WorkItemKind::Tool,
                status: WorkItemStatus::Completed,
                tool_name: Some("evb_run_action".into()),
                action: Some("page_ops.delete_selected".into()),
                target: del_target,
                dry_run: false,
                call: Some("d1".into()),
                detail: None,
                text: String::new(),
            },
        ];
        conversation
            .turn_outcomes
            .insert(1, WorkItemStatus::Completed);
        conversation
            .turn_outcomes
            .insert(2, WorkItemStatus::Completed);

        let rows = build_timeline_rows(conversation);
        let work_groups: Vec<(u64, &[&WorkItem])> = rows
            .iter()
            .filter_map(|row| match row {
                TimelineRow::Work { turn, items, .. } => Some((*turn, items.as_slice())),
                TimelineRow::Message { .. } => None,
            })
            .collect();
        assert_eq!(
            work_groups.len(),
            4,
            "commentary splits each turn into two groups"
        );
        let settlements = work::write_settlements(&conversation.work_items);

        // Turn 1 group 1: Save retried in group 2 -> heading is neutral, inner row stays Failed.
        let save_g1 = work::summarize_work(
            work_groups[0].1,
            conversation.turn_outcomes.get(&1).copied(),
            &settlements,
        );
        assert_eq!(save_g1.state, work::WorkState::Completed);
        assert_eq!(save_g1.status_key, None);
        assert_eq!(
            work::describe_work_item(work_groups[0].1[0]).state,
            work::WorkState::Failed
        );

        // Turn 2 group 1: Delete Selected failed on page 1, succeeded on page 2 -> heading stays Failed!
        let del_g1 = work::summarize_work(
            work_groups[2].1,
            conversation.turn_outcomes.get(&2).copied(),
            &settlements,
        );
        assert_eq!(del_g1.state, work::WorkState::Failed);
        assert_eq!(del_g1.label_key, "assistant.work.actionDone");
        assert_eq!(del_g1.status_key, Some("assistant.toolPhaseFailed"));
    }

    #[gpui::test]
    fn calm_single_column_copy_button_never_covers_text_and_stays_accessible_at_320(
        cx: &mut TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let owner = DocumentTab {
            tab: "tab-calm-320".into(),
            document: Some(1),
        };
        let mut user = test_message(
            Role::User,
            "Check the table on page 14 and add bookmarks for each genus.",
            None,
        );
        user.images = vec!["p14-table-crop.png".into()];
        let answer = test_message(
            Role::Assistant,
            "Added six genus bookmarks from the identification key on page 14 through the appendix without gaps or overlap.",
            None,
        );
        let (key, _chat_dir) = cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            runtime::install_with(Some(dir.path().to_path_buf()), true, Vec::new(), cx);
            install_test_chat(&owner, vec![user, answer], Vec::new(), cx)
        });
        let harness_owner = owner.clone();
        let handle = cx.open_window(size(px(320.), px(440.)), |_, _| TimelineHarness {
            owner: harness_owner,
            key,
            scroll: ScrollHandle::new(),
            force_released: false,
        });
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.simulate_accessibility_activation();
        cx.refresh().unwrap();
        cx.run_until_parked();

        let user_box = cx.debug_bounds("assistant-user-bubble-0").unwrap();
        let body_box = cx.debug_bounds("assistant-message-body-1").unwrap();
        let copy_box = cx.debug_bounds("assistant-copy-message-1").unwrap();

        assert!(
            (f32::from(user_box.left()) - f32::from(body_box.left())).abs() <= 1.0
                && (f32::from(user_box.size.width) - f32::from(body_box.size.width)).abs() <= 1.0,
            "user bubble must share full single column with answer: user={user_box:?} body={body_box:?}"
        );
        assert!(
            f32::from(copy_box.top()) >= f32::from(body_box.bottom()) - 0.5,
            "copy button must never overlap answer text at 320px: copy={copy_box:?} body={body_box:?}"
        );
        cx.update(|window, cx| {
            let copy_label = text(cx, "assistant.copyMessage");
            let nodes = crate::ui::a11y_nodes(window);
            assert!(
                nodes
                    .values()
                    .any(|n| n["aria"]["role"] == "Button" && n["aria"]["label"] == copy_label),
                "screen reader must always find the Copy button even when unhovered"
            );
        });
    }

    #[gpui::test]
    fn error_collapses_to_muted_notice_when_retry_starts_or_later_message_follows(
        cx: &mut TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let owner = DocumentTab {
            tab: "tab-error-retry".into(),
            document: Some(1),
        };
        let err = test_message(
            Role::Notice,
            "Provider error",
            Some(Notice::new(
                "dialogs.agentAssistant.providerReported",
                &[("provider", "Codex"), ("detail", "timeout")],
            )),
        );
        let (key, _chat_dir) = cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            runtime::install_with(Some(dir.path().to_path_buf()), true, Vec::new(), cx);
            install_test_chat(
                &owner,
                vec![test_message(Role::User, "Compare page 18.", None), err],
                Vec::new(),
                cx,
            )
        });
        let harness_owner = owner.clone();
        let harness_key = key.clone();
        let handle = cx.open_window(size(px(360.), px(440.)), |_, _| TimelineHarness {
            owner: harness_owner,
            key: harness_key,
            scroll: ScrollHandle::new(),
            force_released: false,
        });
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.refresh().unwrap();
        cx.run_until_parked();

        assert!(cx.debug_bounds("assistant-error-1").is_some());
        assert!(cx.debug_bounds("assistant-notice-1").is_none());

        // Starting a retry ("Working") collapses the old error into one muted notice line.
        cx.update(|window, cx| {
            let chat = cx
                .global_mut::<Assistant>()
                .chats
                .as_mut()
                .unwrap()
                .open_for_test(&key, Driver::Codex);
            chat.status = Status::Streaming;
            window.draw(cx).clear(cx);
        });
        assert!(cx.debug_bounds("assistant-error-1").is_none());
        assert!(cx.debug_bounds("assistant-notice-1").is_some());

        // Once the retry settles and a later turn exists, the older error stays muted.
        cx.update(|window, cx| {
            let chat = cx
                .global_mut::<Assistant>()
                .chats
                .as_mut()
                .unwrap()
                .open_for_test(&key, Driver::Codex);
            chat.status = Status::Idle;
            chat.messages
                .push(test_message(Role::Assistant, "Retried answer.", None));
            window.draw(cx).clear(cx);
        });
        assert!(cx.debug_bounds("assistant-error-1").is_none());
        assert!(cx.debug_bounds("assistant-notice-1").is_some());
    }

    #[gpui::test]
    fn scripted_long_run_with_fast_tools_and_pauses_never_shows_completion_before_turn_ends(
        cx: &mut gpui::TestAppContext,
    ) {
        // 1. All 9 locales have every new phase and waiting/kept-draft string.
        for (index, (code, _)) in LANGUAGES.iter().enumerate() {
            let strings = Strings::new(index);
            for key in [
                "assistant.work.phaseReadingPages",
                "assistant.work.phaseCheckingPageNumbers",
                "assistant.work.phaseMatchingContents",
                "assistant.work.phaseAddingBookmarks",
                "assistant.work.phaseSaving",
                "assistant.cancelWaiting",
                "assistant.restoreDraft",
                "assistant.dismissKeptDraft",
            ] {
                assert_ne!(strings.text(key), key, "{code} missing {key}");
            }
            for count in [1usize, 2, 5] {
                assert_ne!(
                    strings.count("assistant.waitingCount", count),
                    "assistant.waitingCount",
                    "{code} missing waitingCount"
                );
                assert_ne!(
                    strings.count("assistant.keptDrafts", count),
                    "assistant.keptDrafts",
                    "{code} missing keptDrafts"
                );
            }
        }

        // 2. Phase rate-limiting: rapid 0.2s tool changes never flash; pauses keep the last phase.
        let mut state = TimelineState::default();
        let t0 = std::time::Instant::now();
        let make_item =
            |id: u64, tool: &str, action: Option<&str>, status: WorkItemStatus| WorkItem {
                id,
                turn: 7,
                before_message: 1,
                kind: WorkItemKind::Tool,
                status,
                tool_name: Some(tool.into()),
                action: action.map(str::to_owned),
                target: None,
                dry_run: false,
                call: None,
                detail: None,
                text: String::new(),
            };
        let read_done = make_item(
            1,
            "evb_read_document_pages",
            None,
            WorkItemStatus::Completed,
        );
        let nums_done = make_item(
            2,
            "evb_read_action",
            Some("page_labels.read"),
            WorkItemStatus::Completed,
        );
        let toc_done = make_item(
            3,
            "evb_read_action",
            Some("toc.read"),
            WorkItemStatus::Completed,
        );
        let bm_running = make_item(
            4,
            "evb_run_action",
            Some("bookmarks.apply_plan"),
            WorkItemStatus::Streaming,
        );
        let mut thinking = make_item(5, "", None, WorkItemStatus::Streaming);
        thinking.kind = WorkItemKind::Reasoning;

        assert_eq!(
            state.sync_active_phase(Some(7), work::active_phase_key(&[&read_done]), t0),
            Some("assistant.work.phaseReadingPages")
        );
        // 0.2 s later a fast second tool finishes -> phase holds (no 0.2s flicker).
        assert_eq!(
            state.sync_active_phase(
                Some(7),
                work::active_phase_key(&[&read_done, &nums_done]),
                t0 + Duration::from_millis(200),
            ),
            Some("assistant.work.phaseReadingPages")
        );
        // After 1.0 s the phase advances to the latest action and holds during a model pause + reasoning.
        assert_eq!(
            state.sync_active_phase(
                Some(7),
                work::active_phase_key(&[&read_done, &nums_done, &toc_done, &thinking]),
                t0 + Duration::from_millis(1050),
            ),
            Some("assistant.work.phaseMatchingContents")
        );
        // Another second later, bookmarks write updates cleanly.
        assert_eq!(
            state.sync_active_phase(
                Some(7),
                work::active_phase_key(&[&read_done, &nums_done, &toc_done, &bm_running]),
                t0 + Duration::from_millis(2100),
            ),
            Some("assistant.work.phaseAddingBookmarks")
        );
        // A finished save says so no longer while the model goes on.
        for (status, phase) in [
            (WorkItemStatus::Streaming, "assistant.work.phaseSaving"),
            (WorkItemStatus::Completed, "assistant.work.reasoningActive"),
        ] {
            let save = make_item(6, "evb_run_action", Some("file.save"), status);
            assert_eq!(work::active_phase_key(&[&save, &thinking]), Some(phase));
        }
        // Turn end clears active phase.
        assert_eq!(
            state.sync_active_phase(None, None, t0 + Duration::from_millis(2500)),
            None
        );

        // 3. Visual GPUI check: between completed tool calls while the turn is still Streaming,
        //    only ONE stable busy row (`assistant-status`) renders — NEVER a finished work group.
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            crate::assistant::runtime::install_with(None, false, Vec::new(), cx);
        });
        let owner = DocumentTab {
            tab: "busy-phase".into(),
            document: Some(7),
        };
        let (key, _chat_dir) = cx.update(|cx| {
            super::super::ensure(&owner, cx);
            let mut prompt = test_message(Role::User, "Add bookmarks for this book.", None);
            prompt.turn = Some(7);
            install_test_chat(
                &owner,
                vec![prompt],
                vec![read_done.clone(), nums_done.clone()],
                cx,
            )
        });
        cx.update(|cx| {
            let chat = cx
                .global_mut::<Assistant>()
                .chats
                .as_mut()
                .unwrap()
                .open_for_test(&key, Driver::Codex);
            chat.status = Status::Streaming;
            chat.set_active_turn_for_test(Some(7));
            chat.turn_started_at = Some(std::time::Instant::now());
        });
        let handle = cx.open_window(size(px(320.), px(420.)), |_, _| TimelineHarness {
            owner: owner.clone(),
            key: key.clone(),
            scroll: ScrollHandle::new(),
            force_released: false,
        });
        let mut visual = VisualTestContext::from_window(handle.into(), cx);
        visual.refresh().unwrap();
        visual.run_until_parked();
        assert!(
            visual.debug_bounds("assistant-status").is_some(),
            "busy turn must always show the single busy status row"
        );
        assert!(
            visual.debug_bounds("assistant-work-group-1").is_none(),
            "active turn must never show a completed work group while still running"
        );
        // Expanding the busy row reveals the single actions in history while still running.
        let trigger = visual
            .debug_bounds("assistant-work-disclosure-1-trigger")
            .expect("busy row with actions must be expandable");
        visual.simulate_click(trigger.center(), gpui::Modifiers::none());
        visual.run_until_parked();
        assert!(visual.debug_bounds("assistant-work-entry-1-0").is_some());
        assert!(visual.debug_bounds("assistant-work-entry-1-1").is_some());

        // Only once the turn actually ends does the finished work group appear.
        visual.update(|window, cx| {
            let chat = cx
                .global_mut::<Assistant>()
                .chats
                .as_mut()
                .unwrap()
                .open_for_test(&key, Driver::Codex);
            chat.status = Status::Idle;
            chat.turn_outcomes.insert(7, WorkItemStatus::Completed);
            window.draw(cx).clear(cx);
        });
        assert!(visual.debug_bounds("assistant-status").is_none());
        assert!(visual.debug_bounds("assistant-work-group-1").is_some());
    }

    #[gpui::test]
    fn active_status_and_disclosure_omit_seconds_from_a11y_and_timer_stops_when_idle_or_hidden(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::assistant::{
            chat::{WorkItemKind, WorkItemStatus},
            providers::Driver,
        };
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            crate::assistant::runtime::install_with(None, false, Vec::new(), cx);
        });
        let owner = DocumentTab {
            tab: "busy-a11y-timer".into(),
            document: Some(11),
        };
        let (key, _chat_dir) = cx.update(|cx| {
            super::super::ensure(&owner, cx);
            cx.global_mut::<Assistant>()
                .panels
                .get_mut(&owner)
                .unwrap()
                .open = true;
            let mut prompt = test_message(Role::User, "Summarize page 1.", None);
            prompt.turn = Some(9);
            install_test_chat(&owner, vec![prompt], Vec::new(), cx)
        });
        cx.update(|cx| {
            let chat = cx
                .global_mut::<Assistant>()
                .chats
                .as_mut()
                .unwrap()
                .open_for_test(&key, Driver::Codex);
            chat.status = Status::Streaming;
            chat.set_active_turn_for_test(Some(9));
            chat.turn_started_at = Some(std::time::Instant::now() - Duration::from_secs(42));
        });

        let handle = cx.open_window(size(px(360.), px(420.)), |_, _| TimelineHarness {
            owner: owner.clone(),
            key: key.clone(),
            scroll: ScrollHandle::new(),
            force_released: false,
        });
        let mut visual = VisualTestContext::from_window(handle.into(), cx);
        visual.simulate_accessibility_activation();
        visual.refresh().unwrap();
        visual.run_until_parked();

        // 1. With no tools yet: accessible status must omit the changing "42s" seconds.
        visual.update(|window, _| {
            let status_labels: Vec<String> = crate::ui::a11y_nodes(window)
                .values()
                .filter(|n| n["aria"]["role"] == "Status")
                .filter_map(|n| n["aria"]["label"].as_str().map(str::to_owned))
                .collect();
            assert!(
                !status_labels.is_empty(),
                "expected Status node in a11y tree"
            );
            for label in &status_labels {
                assert!(
                    !label.contains("42s"),
                    "accessible status must omit changing seconds, got: {label:?}"
                );
            }
        });

        // 2. With a tool item: disclosure button accessible name must also omit "42s".
        visual.update(|window, cx| {
            let chat = cx
                .global_mut::<Assistant>()
                .chats
                .as_mut()
                .unwrap()
                .open_for_test(&key, Driver::Codex);
            chat.work_items.push(WorkItem {
                id: 1,
                turn: 9,
                before_message: 1,
                kind: WorkItemKind::Tool,
                status: WorkItemStatus::Completed,
                tool_name: Some("evb_read_action".into()),
                action: Some("document.read_pages".into()),
                target: None,
                dry_run: false,
                call: None,
                detail: None,
                text: String::new(),
            });
            window.draw(cx).clear(cx);
        });
        visual.update(|window, _| {
            let button_labels: Vec<String> = crate::ui::a11y_nodes(window)
                .values()
                .filter(|n| n["aria"]["role"] == "Button")
                .filter_map(|n| n["aria"]["label"].as_str().map(str::to_owned))
                .collect();
            let reading = button_labels
                .iter()
                .find(|l| l.contains("Reading pages"))
                .expect("expected disclosure button labeled Reading pages");
            assert!(
                !reading.contains("42s"),
                "disclosure accessible label must omit changing seconds, got: {reading:?}"
            );
        });

        // 3. Timer is active while running and visible, stops when nothing runs,
        //    and stops when the panel is hidden.
        let has_timer = |visual: &mut VisualTestContext| {
            visual.update(|_, cx| cx.global::<Assistant>().panels[&owner].timer_task.is_some())
        };
        assert!(has_timer(&mut visual), "timer must run while busy and open");

        // Nothing runs -> timer stops.
        visual.update(|window, cx| {
            let chat = cx
                .global_mut::<Assistant>()
                .chats
                .as_mut()
                .unwrap()
                .open_for_test(&key, Driver::Codex);
            chat.status = Status::Idle;
            window.draw(cx).clear(cx);
        });
        assert!(
            !has_timer(&mut visual),
            "timer must stop when nothing is running"
        );

        // Start busy again -> timer runs.
        visual.update(|window, cx| {
            let chat = cx
                .global_mut::<Assistant>()
                .chats
                .as_mut()
                .unwrap()
                .open_for_test(&key, Driver::Codex);
            chat.status = Status::Streaming;
            window.draw(cx).clear(cx);
        });
        assert!(has_timer(&mut visual), "timer must resume when busy again");

        // Panel is hidden (closed while turn still busy; render_timeline stops running):
        // advancing the clock must stop the timer instead of ticking forever.
        visual.update(|_, cx| {
            cx.global_mut::<Assistant>()
                .panels
                .get_mut(&owner)
                .unwrap()
                .open = false;
        });
        visual.executor().advance_clock(Duration::from_secs(2));
        visual.run_until_parked();
        assert!(
            !has_timer(&mut visual),
            "timer must stop once the panel is hidden"
        );

        // Reopen while still busy -> timer resumes, and set_open(false) stops it immediately.
        visual.update(|window, cx| {
            super::super::set_open(&owner, None, true, window, cx);
            window.draw(cx).clear(cx);
        });
        assert!(
            has_timer(&mut visual),
            "timer resumes when reopened while busy"
        );
        visual.update(|window, cx| {
            super::super::set_open(&owner, None, false, window, cx);
        });
        assert!(
            !has_timer(&mut visual),
            "set_open(false) must stop the timer immediately"
        );
    }
}
