//! Window toast stack (W15): Stable's `AppToaster`, `AppToastDismissAll` and
//! `useFailureToast` on the component layer.
//!
//! Each workspace window owns one `Entity<ToastHost>`, renders it with
//! [`toast_layer`] from its root, and routes notices, failures and progress
//! indicators into it. Lifetimes follow Stable: 5 s by default, 10 s for
//! failures, and persistent until dismissed for recovery failures (W08),
//! scan-cleanup source loss (PR-S15), kept-original notices (ED-24) and live
//! progress indicators.

use crate::shell::{
    settings::Settings,
    status::{Message as _, Voice},
    theme::{KeyboardControl, Theme},
};
use crate::ui::ControlStates as _;
use crate::ui::{Button, ButtonLook, Press, tokens, tooltip::TooltipExt as _};
use evb_ui::Look;
use gpui::{
    AnyElement, App, AppContext as _, AvailableSpace, Bounds, BoxShadow, ClickEvent, ClipboardItem,
    Context, Entity, FocusHandle, Global, InteractiveElement as _, IntoElement, KeyDownEvent,
    MouseButton, ParentElement as _, Pixels, Render, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, WeakFocusHandle,
    Window, WindowId, canvas, deferred, div, point, prelude::FluentBuilder as _, px, relative,
    rgba,
};
use gpui_component::{Icon, Sizable as _, Size};
use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    hash::{Hash, Hasher},
    rc::Rc,
    time::{Duration, Instant},
};

/// Paint order of the toast layer (`--app-z-toast`, priority 100).
const TOAST_PRIORITY: usize = tokens::Z_TOAST as usize;
/// Stable default toast lifetime (`useToast`).
pub const DEFAULT_LIFETIME: Duration = Duration::from_secs(5);
/// Stable failure toast lifetime (`FAILURE_TOAST_DURATION_MS`).
pub const FAILURE_LIFETIME: Duration = Duration::from_secs(10);
/// A saved file's toast carries actions (`REVEAL_TOAST_DURATION_MS`).
pub const SAVED_FILE_LIFETIME: Duration = Duration::from_secs(8);
/// Tick granularity for countdown timers (paused while hovered or expanded).
const CLOCK_TICK: Duration = Duration::from_millis(100);
/// Maximum non-persistent cards shown at once (persistent cards are never hidden).
const MAX_TRANSIENT_CARDS: usize = 5;
/// Budget for a collapsed failure card with a two-line description and actions.
const FAILURE_CARD_HEIGHT: f32 = 156.;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ToastTone {
    Info,
    Success,
    Warning,
    Error,
}

impl ToastTone {
    fn icon(self) -> &'static str {
        match self {
            Self::Info => "ph:info",
            Self::Success => "ph:check-circle",
            Self::Warning => "ph:warning",
            Self::Error => "ph:warning-circle",
        }
    }

    fn is_alert(self) -> bool {
        matches!(self, Self::Warning | Self::Error)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ToastLifetime {
    /// 5 s default.
    Default,
    /// 10 s for failures.
    Failure,
    /// Waits for a visible slot before its failure countdown begins.
    QueuedFailure,
    /// 8 s for a saved file.
    SavedFile,
    /// Stays until explicitly dismissed or removed.
    Persistent,
}

impl ToastLifetime {
    pub fn duration(self) -> Option<Duration> {
        match self {
            Self::Default => Some(DEFAULT_LIFETIME),
            Self::Failure | Self::QueuedFailure => Some(FAILURE_LIFETIME),
            Self::SavedFile => Some(SAVED_FILE_LIFETIME),
            Self::Persistent => None,
        }
    }
}

/// Caller-supplied localized chrome strings (never library rust-i18n text).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToastLabels {
    pub dismiss: SharedString,
    pub dismiss_all: SharedString,
    pub details: SharedString,
    pub copy: SharedString,
    pub copied: SharedString,
}

/// Window-scoped callback invoked by toast actions or explicit dismissal.
type WindowCallback = Rc<dyn Fn(&mut Window, &mut App)>;
/// App-scoped callback for a toast lifecycle event.
type AppCallback = Rc<dyn Fn(&mut App)>;

#[derive(Clone, Copy, Hash)]
enum ToastActionStyle {
    Stop,
    Outline,
    Primary,
}

/// An actionable button inside a toast (e.g. Retry, Save As, Show in Folder).
pub struct ToastAction {
    pub id: SharedString,
    pub label: SharedString,
    style: ToastActionStyle,
    pub icon: Option<&'static str>,
    /// Grey in its place while it cannot run.
    pub enabled: bool,
    pub on_click: WindowCallback,
}

impl ToastAction {
    pub fn new(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        on_click: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            style: ToastActionStyle::Outline,
            icon: None,
            enabled: true,
            on_click: Rc::new(on_click),
        }
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn stops(mut self) -> Self {
        self.style = ToastActionStyle::Stop;
        self
    }

    pub fn primary(mut self) -> Self {
        self.style = ToastActionStyle::Primary;
        self
    }

    #[cfg(test)]
    pub fn is_primary(&self) -> bool {
        matches!(self.style, ToastActionStyle::Primary)
    }

    pub fn icon(mut self, icon: &'static str) -> Self {
        self.icon = Some(icon);
        self
    }
}

/// A toast card shown in [`ToastHost`].
pub struct ToastItem {
    pub id: SharedString,
    pub tone: ToastTone,
    pub title: SharedString,
    pub description: Option<SharedString>,
    /// The phase of a running task and what it says, after the title once it has lasted.
    pub phase: Option<(&'static str, SharedString)>,
    /// Technical details revealed by the collapsible Details toggle.
    pub details: Option<SharedString>,
    /// Text copied to the clipboard by the toast's Copy button.
    pub copy_text: Option<SharedString>,
    pub lifetime: ToastLifetime,
    pub dismissible: bool,
    /// Whether this toast is currently visible on screen (e.g. its tab is active).
    /// Hidden toasts keep their countdown and retired state across tab switches.
    pub visible: bool,
    /// Pauses this toast's countdown while its window is inactive (external open failures).
    pub wait_for_active_window: bool,
    /// Optional monotonic revision so a new outcome of the same job with identical
    /// wording always shows as a fresh toast.
    pub revision: Option<u64>,
    pub countdown: bool,
    pub spinning: bool,
    pub progress_percent: Option<u8>,
    pub show_status_icon: bool,
    pub actions: Vec<ToastAction>,
    /// Called once when explicitly dismissed (individually or via Dismiss all).
    pub on_dismiss: Option<WindowCallback>,
    on_shown: Option<AppCallback>,
    /// Called once when an auto-expiring toast times out.
    pub on_expire: Option<AppCallback>,
}

impl ToastItem {
    pub fn new(
        id: impl Into<SharedString>,
        tone: ToastTone,
        title: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            tone,
            title: title.into(),
            description: None,
            phase: None,
            details: None,
            copy_text: None,
            lifetime: match tone {
                ToastTone::Error => ToastLifetime::Failure,
                ToastTone::Info | ToastTone::Success | ToastTone::Warning => ToastLifetime::Default,
            },
            dismissible: true,
            visible: true,
            wait_for_active_window: false,
            revision: None,
            countdown: false,
            spinning: false,
            progress_percent: None,
            show_status_icon: true,
            actions: Vec::new(),
            on_dismiss: None,
            on_shown: None,
            on_expire: None,
        }
    }

    /// Builds an error toast from user-facing `title`, optional `description`, and
    /// optional technical `reason`. When `reason` adds no information beyond `title`
    /// or `description`, both `details` and `copy_text` are omitted so no redundant
    /// Details toggle appears.
    pub fn error(
        id: impl Into<SharedString>,
        title: impl Into<SharedString>,
        description: Option<impl Into<SharedString>>,
        reason: Option<impl Into<SharedString>>,
    ) -> Self {
        let mut item = Self::new(id, ToastTone::Error, title);
        if let Some(description) = description {
            item = item.description(description);
        }
        if let Some(reason) = reason {
            item = item.details(reason);
        }
        if let Some(details) = item.details.clone() {
            let mut copy = item.title.to_string();
            if let Some(description) = &item.description {
                copy.push('\n');
                copy.push_str(description);
            }
            copy.push('\n');
            copy.push_str(&details);
            item.copy_text = Some(copy.into());
        }
        item
    }

    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        let description = description.into();
        if !description.is_empty() {
            self.description = Some(description);
        }
        self.normalize_details();
        self
    }

    pub fn details(mut self, details: impl Into<SharedString>) -> Self {
        let details = details.into();
        if !details.is_empty() {
            self.details = Some(details);
        }
        self.normalize_details();
        self
    }

    fn normalize_details(&mut self) {
        let redundant = self.details.as_deref().is_some_and(|details| {
            let trimmed = details.trim();
            trimmed.is_empty()
                || trimmed == self.title.trim()
                || self
                    .description
                    .as_deref()
                    .is_some_and(|description| trimmed == description.trim())
        });
        if redundant {
            self.details = None;
        }
    }

    pub fn copy_text(mut self, text: impl Into<SharedString>) -> Self {
        let text = text.into();
        if !text.is_empty() {
            self.copy_text = Some(text);
        }
        self
    }

    pub fn lifetime(mut self, lifetime: ToastLifetime) -> Self {
        self.lifetime = lifetime;
        self
    }

    pub fn dismissible(mut self, dismissible: bool) -> Self {
        self.dismissible = dismissible;
        self
    }

    pub fn visible(mut self, visible: bool) -> Self {
        self.visible = visible;
        self
    }

    pub fn wait_for_active_window(mut self, wait: bool) -> Self {
        self.wait_for_active_window = wait;
        self
    }

    pub fn revision(mut self, revision: u64) -> Self {
        self.revision = Some(revision);
        self
    }

    pub fn action(mut self, action: ToastAction) -> Self {
        self.actions.push(action);
        self
    }

    pub fn on_dismiss(mut self, on_dismiss: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_dismiss = Some(Rc::new(on_dismiss));
        self
    }

    /// Once the card actually paints inside the window, or is explicitly dismissed.
    pub fn on_shown(mut self, shown: impl FnOnce(&mut App) + 'static) -> Self {
        let once = std::cell::Cell::new(Some(shown));
        self.on_shown = Some(Rc::new(move |cx| {
            if let Some(shown) = once.take() {
                shown(cx);
            }
        }));
        self
    }

    pub fn on_expire(mut self, on_expire: impl Fn(&mut App) + 'static) -> Self {
        self.on_expire = Some(Rc::new(on_expire));
        self
    }

    /// Work that reports its counts here until it ends.
    fn running(&self) -> bool {
        self.tone == ToastTone::Info && !self.dismissible
    }

    fn signature(&self) -> ToastSignature {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.id.hash(&mut hasher);
        self.tone.hash(&mut hasher);
        self.title.hash(&mut hasher);
        self.description.hash(&mut hasher);
        self.phase.hash(&mut hasher);
        self.details.hash(&mut hasher);
        self.copy_text.hash(&mut hasher);
        self.lifetime.hash(&mut hasher);
        self.dismissible.hash(&mut hasher);
        self.wait_for_active_window.hash(&mut hasher);
        self.revision.hash(&mut hasher);
        self.countdown.hash(&mut hasher);
        self.spinning.hash(&mut hasher);
        self.progress_percent.hash(&mut hasher);
        self.show_status_icon.hash(&mut hasher);
        for action in &self.actions {
            action.id.hash(&mut hasher);
            action.label.hash(&mut hasher);
            action.style.hash(&mut hasher);
            action.icon.hash(&mut hasher);
        }
        ToastSignature {
            digest: hasher.finish(),
            revision: self.revision,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct ToastSignature {
    digest: u64,
    revision: Option<u64>,
}

struct Entry {
    group: Option<&'static str>,
    item: ToastItem,
    signature: ToastSignature,
    remaining: Option<Duration>,
    visible: bool,
    /// Has been on screen. The countdown starts then and keeps running in a hidden tab,
    /// so a failure in a background tab waits until its tab is looked at.
    seen: bool,
    /// Waiting for its window to become active before starting its countdown.
    waiting_for_window: bool,
    expanded: bool,
    copied: bool,
    /// The first text of a running operation. Its later counts are not spoken.
    announced: Option<SharedString>,
}

impl Entry {
    fn text(&self) -> SharedString {
        match &self.item.description {
            Some(description) => format!("{}. {description}", self.item.title).into(),
            None => self.item.title.clone(),
        }
    }

    fn voice(&self) -> Voice {
        if self
            .announced
            .as_ref()
            .is_some_and(|text| *text != self.text())
        {
            Voice::Quiet
        } else if self.item.tone.is_alert() {
            Voice::Alert
        } else {
            Voice::Status
        }
    }

    fn counts_down(&self) -> bool {
        !self.waiting_for_window && self.remaining.is_some() && self.item.progress_percent.is_none()
    }

    fn trimmable(&self) -> bool {
        matches!(
            self.item.lifetime,
            ToastLifetime::Default | ToastLifetime::Failure | ToastLifetime::SavedFile
        )
    }
}

/// Toast countdown and retirement state carried across a tab transfer to another window.
#[derive(Clone, Default)]
pub struct ToastCarryover {
    retired: HashMap<SharedString, ToastSignature>,
    remaining: HashMap<(SharedString, ToastSignature), Duration>,
}

/// Per-window toast stack host.
pub struct ToastHost {
    labels: ToastLabels,
    entries: Vec<Entry>,
    transient_slots: usize,
    /// Declarative `(group, id) -> signature` entries already dismissed or
    /// expired so steady-state renders do not immediately reopen them.
    retired: HashMap<(&'static str, SharedString), ToastSignature>,
    /// Last language synced per group so a language change retranslates active and
    /// retired toasts in place without restarting timers or reviving dismissed ones.
    group_languages: HashMap<&'static str, usize>,
    /// Pending countdown / retirement carryover from a tab transferred into this window.
    carryover: HashMap<&'static str, ToastCarryover>,
    hovered: bool,
    /// The stack. F8 moves the focus here, and Tab goes on to the buttons.
    focus: FocusHandle,
    focused: bool,
    /// Where the focus was before F8.
    previous_focus: Option<WeakFocusHandle>,
    focus_watch: Option<[Subscription; 2]>,
    /// Whether this host's window is active; defaults to true when tested without a window.
    window_active: bool,
    last_tick: Option<Instant>,
    clock_running: bool,
}

impl ToastHost {
    pub fn new(labels: ToastLabels, cx: &mut App) -> Entity<Self> {
        cx.new(|cx| Self {
            labels,
            entries: Vec::new(),
            transient_slots: MAX_TRANSIENT_CARDS,
            retired: HashMap::new(),
            group_languages: HashMap::new(),
            carryover: HashMap::new(),
            hovered: false,
            focus: cx.focus_handle(),
            focused: false,
            previous_focus: None,
            focus_watch: None,
            window_active: true,
            last_tick: None,
            clock_running: false,
        })
    }

    pub fn is_empty(&self) -> bool {
        !self.entries.iter().any(|entry| entry.visible)
    }

    pub fn dismissible_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.visible && entry.item.dismissible)
            .count()
    }

    /// Update localized chrome labels; no-op when unchanged.
    pub fn set_labels(&mut self, labels: ToastLabels, cx: &mut Context<Self>) {
        if self.labels != labels {
            self.labels = labels;
            cx.notify();
        }
    }

    /// Capture remaining countdowns and retired signatures for `ids` in `group`
    /// so a tab transferred to another window neither restarts active timers nor
    /// revives dismissed/expired toasts.
    pub fn snapshot_group_state(
        &self,
        group: &'static str,
        ids: &HashSet<SharedString>,
    ) -> ToastCarryover {
        let mut carryover = ToastCarryover::default();
        for ((g, id), &signature) in &self.retired {
            if *g == group && ids.contains(id) {
                carryover.retired.insert(id.clone(), signature);
            }
        }
        for entry in &self.entries {
            if entry.group == Some(group)
                && ids.contains(&entry.item.id)
                && let Some(remaining) = entry.remaining
            {
                carryover
                    .remaining
                    .insert((entry.item.id.clone(), entry.signature), remaining);
            }
        }
        carryover
    }

    /// Merge transferred toast state into `group` before the next `sync_group`.
    pub fn import_group_state(&mut self, group: &'static str, incoming: ToastCarryover) {
        if incoming.retired.is_empty() && incoming.remaining.is_empty() {
            return;
        }
        let target = self.carryover.entry(group).or_default();
        for (id, sig) in incoming.retired {
            target.retired.insert(id, sig);
        }
        for (key, remaining) in incoming.remaining {
            target
                .remaining
                .entry(key)
                .and_modify(|cur| *cur = (*cur).min(remaining))
                .or_insert(remaining);
        }
    }

    /// Tracks whether the owning window is active so notices marked `wait_for_active_window`
    /// stay paused until the window has been active, then run for their full lifetime.
    pub fn set_window_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.window_active == active {
            return;
        }
        self.advance(cx);
        self.window_active = active;
        if active {
            for entry in &mut self.entries {
                entry.waiting_for_window = false;
            }
            self.ensure_clock(cx);
        }
        cx.notify();
    }

    /// Push or update an imperative toast by its `id`. Repeat pushes with the
    /// same `id` update the card in place and refresh its lifetime rather than
    /// stacking duplicates.
    pub fn push(&mut self, item: ToastItem, cx: &mut Context<Self>) {
        let signature = item.signature();
        let remaining = item.lifetime.duration();
        let visible = item.visible;
        let waiting_for_window = item.wait_for_active_window && !self.window_active;
        if let Some(existing) = self
            .entries
            .iter_mut()
            .find(|entry| entry.group.is_none() && entry.item.id == item.id)
        {
            let content_changed = existing.signature != signature;
            existing.item = item;
            existing.signature = signature;
            existing.remaining = remaining;
            existing.visible = visible;
            existing.seen = visible;
            existing.waiting_for_window = waiting_for_window;
            if content_changed {
                existing.copied = false;
            }
        } else {
            self.entries.push(Entry {
                group: None,
                item,
                signature,
                remaining,
                visible,
                seen: visible,
                waiting_for_window,
                expanded: false,
                copied: false,
                announced: None,
            });
            self.trim_transient();
        }
        self.ensure_clock(cx);
        cx.notify();
    }

    /// Reconcile a declarative notice group (such as open tabs' notices).
    /// Identical `(id, signature)` items only refresh their closures and
    /// visibility with no timer reset and no redundant `cx.notify()`.
    /// Hidden entries (`visible == false`) keep their remaining countdown and
    /// retired state across tab switches; a locale change updates translations
    /// in place without restarting countdowns or reviving retired toasts.
    pub fn sync_group(
        &mut self,
        group: &'static str,
        items: Vec<ToastItem>,
        cx: &mut Context<Self>,
    ) {
        let desired_ids: HashSet<SharedString> = items.iter().map(|item| item.id.clone()).collect();
        let current_language = cx
            .try_global::<Settings>()
            .map_or(0, |settings| settings.active.strings.language);
        let locale_changed = self
            .group_languages
            .get(group)
            .is_some_and(|prev| *prev != current_language);
        self.group_languages.insert(group, current_language);
        let mut changed = false;

        // Clear retired keys whose underlying condition disappeared.
        self.retired
            .retain(|(g, id), _| *g != group || desired_ids.contains(id));

        // Remove active group entries whose condition disappeared.
        let before = self.entries.len();
        self.entries
            .retain(|entry| entry.group != Some(group) || desired_ids.contains(&entry.item.id));
        if self.entries.len() != before {
            changed = true;
        }

        for item in items {
            let signature = item.signature();
            let visible = item.visible;
            let key = (group, item.id.clone());

            if locale_changed {
                if let Some(retired_sig) = self.retired.get_mut(&key)
                    && retired_sig.revision == item.revision
                {
                    *retired_sig = signature;
                    continue;
                }
                if let Some(existing) = self.entries.iter_mut().find(|entry| {
                    entry.group == Some(group)
                        && entry.item.id == item.id
                        && entry.signature.revision == item.revision
                }) {
                    existing.item = item;
                    existing.signature = signature;
                    existing.visible = visible;
                    existing.seen |= visible;
                    changed = true;
                    continue;
                }
            }

            if self.retired.get(&key) == Some(&signature) {
                continue;
            }
            self.retired.remove(&key);
            if let Some(existing) = self
                .entries
                .iter_mut()
                .find(|entry| entry.group == Some(group) && entry.item.id == item.id)
            {
                if existing.signature == signature {
                    // Refresh closures and visibility only; keep timer, expanded and copied untouched.
                    if existing.visible != visible {
                        existing.visible = visible;
                        existing.seen |= visible;
                        changed = true;
                    }
                    let enabled = |actions: &[ToastAction]| -> Vec<bool> {
                        actions.iter().map(|action| action.enabled).collect()
                    };
                    changed |= enabled(&existing.item.actions) != enabled(&item.actions);
                    existing.item.actions = item.actions;
                    existing.item.on_dismiss = item.on_dismiss;
                    existing.item.on_shown = item.on_shown;
                    existing.item.on_expire = item.on_expire;
                } else {
                    existing.remaining = item.lifetime.duration();
                    existing.signature = signature;
                    existing.item = item;
                    existing.visible = visible;
                    existing.seen = visible;
                    existing.copied = false;
                    changed = true;
                }
            } else {
                let carried = self.carryover.get_mut(group);
                if let Some(carry) = carried {
                    if carry.retired.get(&item.id) == Some(&signature) {
                        carry.retired.remove(&item.id);
                        self.retired.insert(key, signature);
                        continue;
                    }
                    carry.retired.remove(&item.id);
                }
                let remaining = self
                    .carryover
                    .get_mut(group)
                    .and_then(|carry| carry.remaining.remove(&(item.id.clone(), signature)))
                    .or_else(|| item.lifetime.duration());
                self.entries.push(Entry {
                    group: Some(group),
                    item,
                    signature,
                    remaining,
                    visible,
                    seen: visible,
                    waiting_for_window: false,
                    expanded: false,
                    copied: false,
                    announced: None,
                });
                changed = true;
            }
        }

        if let Some(carry) = self.carryover.get(group)
            && carry.retired.is_empty()
            && carry.remaining.is_empty()
        {
            self.carryover.remove(group);
        }

        if !self.entries.iter().any(|entry| entry.visible) {
            self.hovered = false;
        }

        if changed {
            self.trim_transient();
            self.ensure_clock(cx);
            cx.notify();
        }
    }

    /// Programmatically remove a toast by `id` without invoking `on_dismiss`.
    pub fn remove(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        let before = self.entries.len();
        self.entries.retain(|entry| entry.item.id.as_ref() != id);
        if self.entries.len() != before {
            cx.notify();
            true
        } else {
            false
        }
    }

    /// Explicitly dismiss one toast by `id`, invoking its `on_dismiss` once.
    pub fn dismiss(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.item.id.as_ref() == id)
        else {
            return false;
        };
        let entry = self.entries.remove(index);
        if let Some(group) = entry.group {
            self.retired
                .insert((group, entry.item.id.clone()), entry.signature);
        }
        if let Some(shown) = entry.item.on_shown {
            shown(cx);
        }
        if let Some(on_dismiss) = entry.item.on_dismiss {
            on_dismiss(window, cx);
        }
        cx.notify();
        true
    }

    /// Dismiss every visible dismissible toast, invoking `on_dismiss` once on each.
    pub fn dismiss_all(&mut self, window: &mut Window, cx: &mut Context<Self>) -> usize {
        let mut callbacks = Vec::new();
        let mut dismissed = 0usize;
        let mut kept = Vec::with_capacity(self.entries.len());
        for entry in self.entries.drain(..) {
            if entry.visible && entry.item.dismissible {
                dismissed += 1;
                if let Some(group) = entry.group {
                    self.retired
                        .insert((group, entry.item.id.clone()), entry.signature);
                }
                if let Some(shown) = entry.item.on_shown {
                    shown(cx);
                }
                if let Some(on_dismiss) = entry.item.on_dismiss {
                    callbacks.push(on_dismiss);
                }
            } else {
                kept.push(entry);
            }
        }
        self.entries = kept;
        for on_dismiss in callbacks {
            on_dismiss(window, cx);
        }
        if dismissed > 0 {
            cx.notify();
        }
        dismissed
    }

    fn toggle_details(&mut self, id: &str, cx: &mut Context<Self>) {
        self.advance(cx);
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.item.id.as_ref() == id)
        {
            entry.expanded = !entry.expanded;
            cx.notify();
        }
    }

    fn copy_toast(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.item.id.as_ref() == id)
        else {
            return;
        };
        let Some(text) = entry.item.copy_text.clone() else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
        // W15: copied details keep the toast's remaining duration intact.
        entry.copied = true;
        cx.notify();
    }

    fn queued_visibility(&self) -> impl FnMut(&Entry) -> bool + use<> {
        let mut slots = self.transient_slots.saturating_sub(
            self.entries
                .iter()
                .filter(|entry| entry.visible && entry.trimmable())
                .count(),
        );
        move |entry| {
            if !entry.visible {
                return false;
            }
            if entry.item.lifetime != ToastLifetime::QueuedFailure {
                return true;
            }
            let visible = slots > 0;
            slots = slots.saturating_sub(1);
            visible
        }
    }

    fn trim_transient(&mut self) {
        let count = self
            .entries
            .iter()
            .filter(|entry| entry.visible && entry.trimmable())
            .count();
        let mut excess = count.saturating_sub(MAX_TRANSIENT_CARDS);
        self.entries.retain(|entry| {
            if excess > 0 && entry.visible && entry.trimmable() {
                excess -= 1;
                false
            } else {
                true
            }
        });
    }

    /// Hovering pauses every countdown at what its bar shows.
    fn set_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.advance(cx);
        self.hovered = hovered;
        cx.notify();
    }

    fn set_focused(&mut self, focused: bool, cx: &mut Context<Self>) {
        self.advance(cx);
        self.focused = focused;
        cx.notify();
    }

    /// Moves the keyboard to the visible toasts, as F8 does in Stable. False when there are none.
    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.is_empty() {
            return false;
        }
        if !self.focused {
            self.previous_focus = window.focused(cx).map(|handle| handle.downgrade());
        }
        self.focus.focus(window, cx);
        true
    }

    /// A focused toast is gone. The stack takes the focus while other toasts remain.
    pub fn keep_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.focused && !self.focus.is_focused(window) && self.focus(window, cx)
    }

    fn leave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_focused(false, cx);
        match self
            .previous_focus
            .take()
            .and_then(|handle| handle.upgrade())
        {
            Some(handle) => handle.focus(window, cx),
            None => window.blur(cx),
        }
    }

    /// The time since the last tick, which the bars already show.
    fn since_tick(&self, cx: &App) -> Duration {
        if self.paused() {
            return Duration::ZERO;
        }
        let now = cx.background_executor().now();
        self.last_tick
            .map(|tick| now.saturating_duration_since(tick))
            .unwrap_or_default()
    }

    fn needs_clock(&self) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.seen && !entry.waiting_for_window && entry.remaining.is_some())
    }

    fn paused(&self) -> bool {
        let mut visible = self.queued_visibility();
        self.hovered
            || self.focused
            || self
                .entries
                .iter()
                .any(|entry| visible(entry) && entry.expanded)
    }

    fn ensure_clock(&mut self, cx: &mut Context<Self>) {
        if self.clock_running || !self.needs_clock() {
            return;
        }
        self.clock_running = true;
        self.last_tick = Some(cx.background_executor().now());
        cx.spawn(async move |host, cx| {
            loop {
                cx.background_executor().timer(CLOCK_TICK).await;
                let keep_running = host.update(cx, |host, cx| {
                    host.advance(cx);
                    host.clock_running = host.needs_clock();
                    if !host.clock_running {
                        host.last_tick = None;
                    }
                    host.clock_running
                });
                if !matches!(keep_running, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn advance(&mut self, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let elapsed = self
            .last_tick
            .map(|prev| now.saturating_duration_since(prev))
            .unwrap_or_default();
        self.last_tick = Some(now);
        if elapsed.is_zero() {
            return;
        }
        let paused = self.paused();
        let mut expired_callbacks = Vec::new();
        let mut changed = false;
        let mut kept = Vec::with_capacity(self.entries.len());
        let mut visible = self.queued_visibility();
        for mut entry in self.entries.drain(..) {
            let ticks = if entry.waiting_for_window {
                false
            } else if entry.visible {
                !paused && visible(&entry)
            } else {
                entry.seen && entry.item.lifetime != ToastLifetime::QueuedFailure
            };
            if ticks && let Some(remaining) = entry.remaining {
                if remaining <= elapsed {
                    if entry.visible {
                        changed = true;
                    }
                    if let Some(group) = entry.group {
                        self.retired
                            .insert((group, entry.item.id.clone()), entry.signature);
                    }
                    if let Some(on_expire) = entry.item.on_expire {
                        expired_callbacks.push(on_expire);
                    }
                    continue;
                }
                entry.remaining = Some(remaining - elapsed);
                if entry.visible {
                    changed = true;
                }
            }
            kept.push(entry);
        }
        self.entries = kept;
        for on_expire in expired_callbacks {
            on_expire(cx);
        }
        if changed {
            cx.notify();
        }
    }

    #[cfg(test)]
    pub fn visible_ids(&self) -> Vec<SharedString> {
        self.entries
            .iter()
            .filter(|entry| entry.visible)
            .map(|entry| entry.item.id.clone())
            .collect()
    }

    #[cfg(test)]
    pub fn contains(&self, id: &str) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.item.id.as_ref() == id)
    }

    #[cfg(test)]
    pub fn item_for_test(&self, id: &str) -> Option<&ToastItem> {
        self.entries
            .iter()
            .find(|entry| entry.item.id.as_ref() == id)
            .map(|entry| &entry.item)
    }

    #[cfg(test)]
    pub fn ids(&self) -> Vec<SharedString> {
        self.entries
            .iter()
            .map(|entry| entry.item.id.clone())
            .collect()
    }

    #[cfg(test)]
    pub fn remaining(&self, id: &str) -> Option<Duration> {
        self.entries
            .iter()
            .find(|entry| entry.item.id.as_ref() == id)
            .and_then(|entry| entry.remaining)
    }

    #[cfg(test)]
    pub fn is_expanded(&self, id: &str) -> bool {
        self.entries
            .iter()
            .find(|entry| entry.item.id.as_ref() == id)
            .is_some_and(|entry| entry.expanded)
    }

    #[cfg(test)]
    pub fn is_copied(&self, id: &str) -> bool {
        self.entries
            .iter()
            .find(|entry| entry.item.id.as_ref() == id)
            .is_some_and(|entry| entry.copied)
    }

    #[cfg(test)]
    pub fn set_hovered_for_test(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.set_hovered(hovered, cx);
    }
}

pub fn popup_shadows(dark: bool) -> Vec<BoxShadow> {
    let palette = crate::ui::contrast::palette(dark);
    palette
        .shadow_popup
        .iter()
        .map(|s| BoxShadow {
            color: rgba(s.color).into(),
            offset: point(px(s.x), px(s.y)),
            blur_radius: px(s.blur),
            spread_radius: px(s.spread),
            inset: false,
        })
        .collect()
}

impl Render for ToastHost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.is_empty() {
            return div().size_0().into_any_element();
        }
        if self.focus_watch.is_none() {
            let focus = self.focus.clone();
            self.focus_watch = Some([
                cx.on_focus_in(&focus, window, |host, _, cx| host.set_focused(true, cx)),
                cx.on_focus_out(&focus, window, |host, _, _, cx| {
                    host.previous_focus = None;
                    host.set_focused(false, cx);
                }),
            ]);
        }
        let look = Look::of(cx);
        let dark = look.dark;
        let theme = Theme::new(dark);
        let palette = crate::ui::contrast::palette(dark);
        let (popover_bg, popover_fg, muted_bg, muted_fg, border_default, tone_colors) =
            match cx.try_global::<gpui_component::theme::Theme>() {
                Some(ui_theme) => (
                    ui_theme.popover,
                    ui_theme.popover_foreground,
                    ui_theme.muted,
                    ui_theme.muted_foreground,
                    ui_theme.border,
                    (
                        ui_theme.info,
                        ui_theme.success,
                        ui_theme.warning,
                        ui_theme.danger,
                    ),
                ),
                None => (
                    theme.overlay,
                    theme.text,
                    rgba(palette.bg_muted).into(),
                    theme.muted,
                    theme.border,
                    (
                        theme.info,
                        theme.success,
                        rgba(palette.warning_ink).into(),
                        theme.error,
                    ),
                ),
            };
        let shadows = popup_shadows(dark);
        let labels = self.labels.clone();
        let show_dismiss_all = self.dismissible_count() >= 2;
        let window_scale = look.scale(window);
        let bottom =
            (tokens::STATUSBAR_HEIGHT * window_scale).round() + tokens::TOAST_STATUSBAR_GAP;
        let gap = tokens::TOAST_DISMISS_ALL_GAP;
        let available =
            f32::from(window.viewport_size().height) - bottom - tokens::TOAST_DISMISS_ALL_HEIGHT;
        self.transient_slots = ((available / (FAILURE_CARD_HEIGHT * window_scale.max(1.) + gap))
            as usize)
            .clamp(1, MAX_TRANSIENT_CARDS);

        // The clock only decides when a toast ends. Its bar shrinks with every frame.
        let since_tick = self.since_tick(cx);
        let mut visible = self.queued_visibility();
        if !cx.reduce_motion()
            && !self.paused()
            && self
                .entries
                .iter()
                .any(|entry| visible(entry) && entry.counts_down())
        {
            window.request_animation_frame();
        }

        for entry in &mut self.entries {
            if !entry.item.running() {
                entry.announced = None;
            } else if entry.announced.is_none() && entry.visible {
                entry.announced = Some(entry.text());
            }
        }
        let mut newest = None;
        let mut visible = self.queued_visibility();
        let cards: Vec<AnyElement> = self
            .entries
            .iter()
            .filter(|entry| visible(entry))
            .inspect(|entry| newest = Some(entry.text()))
            .map(|entry| {
                let item = &entry.item;
                let id = item.id.clone();
                let tone_color = match item.tone {
                    ToastTone::Info => tone_colors.0,
                    ToastTone::Success => tone_colors.1,
                    ToastTone::Warning => tone_colors.2,
                    ToastTone::Error => tone_colors.3,
                };
                let progress = item
                    .progress_percent
                    .map(|percent| f32::from(percent) / 100.)
                    .or_else(|| {
                        entry
                            .remaining
                            .zip(item.lifetime.duration())
                            .map(|(left, total)| {
                                let left = if entry.waiting_for_window {
                                    left
                                } else {
                                    left.saturating_sub(since_tick)
                                };
                                (left.as_secs_f32() / total.as_secs_f32()).clamp(0., 1.)
                            })
                    });
                // A finished operation, and a new outcome with the same words, is a new message.
                let message_id = SharedString::from(format!(
                    "toast-message-{id}-{}-{}",
                    item.running(),
                    item.revision.unwrap_or_default()
                ));
                let expanded = entry.expanded;
                let copied = entry.copied;
                let details_text = item.details.clone();
                let has_copy = item.copy_text.is_some();

                let scale = look.text_scale();
                let button = |id: String, label: SharedString| {
                    Button::outline(SharedString::from(id), label, theme, scale).small()
                };
                let mut action_buttons: Vec<AnyElement> = item
                    .actions
                    .iter()
                    .map(|action| {
                        let on_click = action.on_click.clone();
                        let look = match action.style {
                            ToastActionStyle::Primary => ButtonLook::Primary,
                            ToastActionStyle::Outline | ToastActionStyle::Stop => {
                                ButtonLook::Outline
                            }
                        };
                        let key = SharedString::from(format!("toast-action-{}", action.id));
                        Button::new(look, key, action.label.clone(), theme, scale)
                            .small()
                            .icon(action.icon)
                            .stops(matches!(action.style, ToastActionStyle::Stop))
                            .press(if action.enabled {
                                Press::run(move |_, window, cx| on_click(window, cx))
                            } else {
                                Press::Refused(None)
                            })
                            .into_any_element()
                    })
                    .collect();

                if has_copy {
                    let copy_id = id.clone();
                    let (copy_label, copy_icon) = if copied {
                        (labels.copied.clone(), "ph:check")
                    } else {
                        (labels.copy.clone(), "ph:copy")
                    };
                    action_buttons.push(
                        button(format!("toast-copy-{id}"), copy_label)
                            .icon(copy_icon)
                            .on_click(cx.listener(move |host, _: &ClickEvent, _, cx| {
                                host.copy_toast(&copy_id, cx);
                            }))
                            .into_any_element(),
                    );
                }

                if expanded
                    && item.tone == ToastTone::Error
                    && details_text.is_some()
                    && crate::app_log::file_path().is_some()
                {
                    let log_label: SharedString = cx
                        .try_global::<Settings>()
                        .map(|settings| settings.active.strings.text("menu.showLog").to_owned())
                        .unwrap_or_else(|| "Show Log".to_owned())
                        .into();
                    action_buttons.push(
                        button(format!("toast-show-log-{id}"), log_label)
                            .icon("ph:folder-open")
                            .on_click(|_, _, cx| crate::app_log::reveal(cx))
                            .into_any_element(),
                    );
                }

                let details_toggle = details_text.as_ref().map(|_| {
                    let toggle_id = id.clone();
                    let toggle_label = labels.details.clone();
                    let chevron = if expanded {
                        "ph:caret-up"
                    } else {
                        "ph:caret-down"
                    };
                    div()
                        .id(SharedString::from(format!("toast-details-toggle-{id}")))
                        .debug_selector(|| format!("toast-details-toggle-{id}"))
                        .role(Role::Button)
                        .keyboard_control(theme)
                        .keeps_press_keys()
                        .aria_label(toggle_label.clone())
                        .aria_expanded(expanded)
                        .flex()
                        .items_center()
                        .gap(px(tokens::SPACE_SM))
                        .text_size(look.font_px(tokens::FONT_SIZE_XS))
                        .text_color(muted_fg)
                        .hover(move |s| s.text_color(popover_fg))
                        .on_mouse_down(MouseButton::Left, |_, window, _| {
                            window.prevent_default();
                        })
                        .on_click(cx.listener(move |host, _: &ClickEvent, _, cx| {
                            host.toggle_details(&toggle_id, cx);
                        }))
                        .child(
                            Icon::empty()
                                .with_size(Size::Size(px(tokens::CONTROL_ICON_XS)))
                                .path(chevron),
                        )
                        .child(toggle_label)
                });

                let details_body = (expanded).then_some(details_text).flatten().map(|details| {
                    div()
                        .id(SharedString::from(format!("toast-details-body-{id}")))
                        .w_full()
                        .max_h(px(140.))
                        .pl(px(tokens::SPACE_3XL))
                        .pr(px(super::Scrollbar::width()))
                        .py(px(tokens::SPACE_LG))
                        .rounded(px(tokens::RADIUS_XS))
                        .border_1()
                        .border_color(border_default)
                        .bg(muted_bg)
                        .font_family(tokens::FONT_MONO[0])
                        .text_size(look.font_px(tokens::FONT_SIZE_XS))
                        .text_color(popover_fg)
                        .whitespace_normal()
                        .child(details)
                        .map(super::scroll_y)
                });

                let phase = item.phase.clone().and_then(|(key, says)| {
                    let id = SharedString::from(format!("toast-phase-{id}"));
                    super::motion::phase(id, key, says, window, cx)
                });
                let dismiss_button = item.dismissible.then(|| {
                    let dismiss_id = id.clone();
                    let dismiss_label = labels.dismiss.clone();
                    div()
                        .id(SharedString::from(format!("toast-dismiss-{id}")))
                        .role(Role::Button)
                        .keyboard_control(theme)
                        .aria_label(dismiss_label.clone())
                        .app_tooltip(dismiss_label, "")
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(tokens::CONTROL_HEIGHT_XS))
                        .rounded(px(tokens::RADIUS_XS))
                        .text_color(muted_fg)
                        .control_states(theme.raised.lifting(popover_fg), false)
                        .on_mouse_down(MouseButton::Left, |_, window, _| {
                            window.prevent_default();
                        })
                        .on_click(cx.listener(move |host, event: &ClickEvent, window, cx| {
                            if super::press::first_click(event.click_count()) {
                                host.dismiss(&dismiss_id, window, cx);
                            }
                        }))
                        .child(
                            Icon::empty()
                                .with_size(Size::Size(px(tokens::CONTROL_ICON_MD)))
                                .path("ph:x"),
                        )
                });

                let card = div()
                    .id(SharedString::from(format!("toast-{id}")))
                    .debug_selector(|| format!("toast-{id}"))
                    .occlude()
                    .relative()
                    .overflow_hidden()
                    .w(px(tokens::TOASTER_WIDTH))
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(tokens::SPACE_9XL))
                    .px(px(tokens::SPACE_12XL))
                    .py(px(tokens::SPACE_9XL))
                    .rounded(px(tokens::RADIUS_XL))
                    .border_1()
                    .border_color(border_default)
                    .bg(popover_bg)
                    .text_color(popover_fg)
                    .shadow(shadows.clone())
                    .children(item.countdown.then_some(super::motion::Countdown))
                    .children((item.spinning || item.show_status_icon).then(|| {
                        div()
                            .flex_none()
                            .pt(px(tokens::SPACE_3XS))
                            .text_color(tone_color)
                            .child(if item.spinning {
                                super::motion::icon(
                                    "ph:circle-notch",
                                    px(tokens::CONTROL_ICON_SM),
                                    tone_color,
                                )
                                .into_any_element()
                            } else {
                                Icon::empty()
                                    .with_size(Size::Size(px(tokens::TOOLBAR_ICON_SIZE)))
                                    .path(item.tone.icon())
                                    .into_any_element()
                            })
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(tokens::SPACE_SM))
                            .child(
                                div()
                                    .id(message_id)
                                    .message(entry.voice(), entry.text())
                                    .flex()
                                    .flex_col()
                                    .gap(px(tokens::SPACE_SM))
                                    .child(
                                        div()
                                            .text_size(look.font_px(tokens::FONT_SIZE_SM))
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(popover_fg)
                                            .whitespace_normal()
                                            .child(match phase {
                                                Some(phase) => {
                                                    format!("{} · {phase}", item.title).into()
                                                }
                                                None => item.title.clone(),
                                            }),
                                    )
                                    .when_some(item.description.clone(), |message, desc| {
                                        message.child(
                                            div()
                                                .text_size(look.font_px(tokens::FONT_SIZE_XS))
                                                .text_color(muted_fg)
                                                .whitespace_normal()
                                                .child(desc),
                                        )
                                    }),
                            )
                            .children(details_toggle)
                            .children(details_body)
                            .when(!action_buttons.is_empty(), |body| {
                                body.child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(tokens::SPACE_LG))
                                        .pt(px(tokens::SPACE_SM))
                                        .children(action_buttons),
                                )
                            }),
                    )
                    .children(item.on_shown.clone().map(|shown| {
                        gpui::canvas(
                            |_, _, _| (),
                            move |bounds, (), window, cx| {
                                let visible = bounds.intersect(&window.content_mask().bounds);
                                if visible.size.width > px(0.) && visible.size.height > px(0.) {
                                    shown(cx);
                                }
                            },
                        )
                        .absolute()
                        .size_full()
                    }))
                    .children(dismiss_button)
                    .children(progress.map(|fraction| {
                        div()
                            .id(SharedString::from(format!("toast-progress-{id}")))
                            .debug_selector(|| format!("toast-progress-{id}"))
                            .when_some(item.progress_percent, |bar, pct| {
                                bar.role(Role::ProgressIndicator)
                                    .aria_label(item.title.clone())
                                    .aria_min_numeric_value(0.)
                                    .aria_max_numeric_value(100.)
                                    .aria_numeric_value(f64::from(pct))
                            })
                            .absolute()
                            .bottom_0()
                            .left_0()
                            .right_0()
                            .h(px(tokens::SPACE_SM * window_scale))
                            .rounded_full()
                            .bg(rgba(palette.bg_accented))
                            .child({
                                let bar = div()
                                    .debug_selector(|| format!("toast-bar-{id}"))
                                    .h_full()
                                    .rounded_full()
                                    .bg(tone_color);
                                let fill = |bar: gpui::Div, fraction| bar.w(relative(fraction));
                                if item.progress_percent.is_some() {
                                    super::motion::glide(bar, "progress", fraction, fill)
                                        .into_any_element()
                                } else {
                                    fill(bar, fraction).into_any_element()
                                }
                            })
                    }));
                super::motion::overlay_in(card, SharedString::from(format!("toast-in-{id}")))
                    .into_any_element()
            })
            .collect();

        let dismiss_all = show_dismiss_all.then(|| {
            let label = labels.dismiss_all.clone();
            div().flex().justify_end().child(
                div()
                    .id("toast-dismiss-all")
                    .occlude()
                    .role(Role::Button)
                    .keyboard_control(theme)
                    .aria_label(label.clone())
                    .flex()
                    .items_center()
                    .gap(px(tokens::SPACE_SM))
                    .h(look.font_px(tokens::TOAST_DISMISS_ALL_HEIGHT))
                    .px(px(tokens::SPACE_9XL))
                    .rounded(px(tokens::RADIUS_FULL))
                    .border_1()
                    .border_color(border_default)
                    .bg(theme.chrome)
                    .text_size(look.font_px(tokens::FONT_SIZE_XS))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(muted_fg)
                    .shadow(shadows.clone())
                    .control_states(theme.raised.lifting(popover_fg), false)
                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                        window.prevent_default();
                    })
                    .on_click(cx.listener(|host, _: &ClickEvent, window, cx| {
                        host.dismiss_all(window, cx);
                    }))
                    .child(
                        Icon::empty()
                            .with_size(Size::Size(px(tokens::ICON_SIZE_XS)))
                            .path("ph:x"),
                    )
                    .child(label),
            )
        });

        let stack = div()
            .id("toast-stack")
            .debug_selector(|| "toast-stack".to_owned())
            .role(Role::Group)
            .when_some(newest, |stack, text| stack.aria_label(text))
            .track_focus(&self.focus)
            .focus_visible(move |style| style.shadow(super::swatch::focus_ring(theme)))
            .on_key_down(cx.listener(|host, event: &KeyDownEvent, window, cx| {
                let stroke = &event.keystroke;
                if stroke.key == "escape" && !stroke.modifiers.modified() {
                    host.leave(window, cx);
                    cx.stop_propagation();
                }
            }))
            .flex()
            .flex_col()
            .items_end()
            .gap(px(gap))
            .on_hover(cx.listener(|host, hovered: &bool, _, cx| host.set_hovered(*hovered, cx)))
            .children(cards)
            .children(dismiss_all);

        let place = move |area: Bounds<Pixels>, window: &mut Window, cx: &mut App| {
            let mut stack = stack.into_any_element();
            let size = stack.layout_as_root(AvailableSpace::min_size(), window, cx);
            let corner = point(px(tokens::TOAST_EDGE_GUTTER), px(bottom));
            let mut at = Bounds::new(area.bottom_right() - corner - size.into(), size);
            let here = window.window_handle().window_id();
            let rows = &mut cx.default_global::<ButtonRows>().0;
            rows.retain(|row| row.upgrade().is_some());
            let rows = rows.clone();
            let mut rows: Vec<_> = rows
                .iter()
                .filter_map(|row| row.upgrade())
                .filter(|row| row.read(cx).0 == here)
                .map(|row| row.read(cx).1.get())
                .collect();
            rows.sort_by_key(|row| std::cmp::Reverse(row.top()));
            for row in rows {
                if at.intersects(&row) {
                    at.origin.y = row.top() - px(gap) - size.height;
                }
            }
            stack.prepaint_at(at.origin, window, cx);
            stack
        };
        deferred(
            canvas(place, |_, mut stack, window, cx| stack.paint(window, cx))
                .absolute()
                .inset_0(),
        )
        .with_priority(TOAST_PRIORITY)
        .into_any_element()
    }
}

/// The rows of buttons on screen. A row that is gone drops its cell.
#[derive(Default)]
struct ButtonRows(Vec<WeakEntity<(WindowId, Cell<Bounds<Pixels>>)>>);

impl Global for ButtonRows {}

/// Marks its `relative` parent as a row of buttons, which no notice may cover.
pub fn button_row() -> impl IntoElement {
    let place = |at, window: &mut Window, cx: &mut App| {
        let row = window.use_keyed_state("button-row", cx, |window, cx| {
            let row = cx.weak_entity();
            cx.default_global::<ButtonRows>().0.push(row);
            cx.on_release(|_, cx| cx.refresh_windows()).detach();
            (window.window_handle().window_id(), Cell::default())
        });
        row.read(cx).1.set(at);
    };
    canvas(place, |_, (), _, _| {}).absolute().inset_0()
}

/// The window's toast overlay layer. Render from the workspace root; it stays
/// mounted so state changes inside [`ToastHost`] repaint immediately, and paints
/// above the window's content at priority 100 (`--app-z-toast`) whenever toasts
/// are active.
pub fn toast_layer(host: &Entity<ToastHost>, _cx: &App) -> AnyElement {
    host.clone().into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::settings::Settings;
    use gpui::{BorrowAppContext as _, TestAppContext, VisualTestContext};
    use std::cell::Cell;

    fn test_labels() -> ToastLabels {
        ToastLabels {
            dismiss: "Dismiss".into(),
            dismiss_all: "Dismiss all".into(),
            details: "Technical details".into(),
            copy: "Copy details".into(),
            copied: "Copied".into(),
        }
    }

    struct LayerHost {
        toasts: Entity<ToastHost>,
    }

    impl Render for LayerHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(toast_layer(&self.toasts, cx))
        }
    }

    fn setup(cx: &mut TestAppContext) -> (Entity<ToastHost>, &mut VisualTestContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
        });
        let toasts = cx.update(|cx| ToastHost::new(test_labels(), cx));
        let host = toasts.clone();
        let (_, visual) = cx.add_window_view(move |_, _| LayerHost { toasts: host });
        (toasts, visual)
    }

    fn draw(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
    }

    #[gpui::test]
    fn a_toast_speaks_its_text_without_its_buttons(cx: &mut TestAppContext) {
        let (toasts, cx) = setup(cx);
        cx.simulate_accessibility_activation();
        toasts.update(cx, |host, cx| {
            host.push(
                ToastItem::new("fail", ToastTone::Error, "Open failed")
                    .description("The file is damaged")
                    .details("detail line")
                    .action(ToastAction::new("retry", "Try again", |_, _| {})),
                cx,
            );
        });
        draw(cx);
        let nodes = cx.update(|window, _| crate::ui::a11y_nodes(window));
        let alert = nodes
            .values()
            .find(|node| node["aria"]["role"] == "Alert")
            .expect("the message");
        assert_eq!(alert["aria"]["label"], "Open failed. The file is damaged");
        assert_eq!(alert["aria"]["value"], "Open failed. The file is damaged");
        assert!(alert["children"].as_array().is_none_or(Vec::is_empty));
        assert!(
            nodes
                .values()
                .any(|node| node["aria"]["label"] == "Try again")
        );
    }

    #[gpui::test]
    fn a_running_toast_speaks_its_start_and_its_end_but_no_count(cx: &mut TestAppContext) {
        let (toasts, cx) = setup(cx);
        let show = |item: ToastItem, cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                toasts.update(cx, |host, cx| host.sync_group("viewer", vec![item], cx));
            });
            draw(cx);
            cx.read(|cx| toasts.read(cx).entries[0].voice())
        };
        let count = |text: &str| {
            ToastItem::new("export", ToastTone::Info, text.to_owned())
                .lifetime(ToastLifetime::Persistent)
                .dismissible(false)
        };
        assert_eq!(show(count("Export 0/9"), cx), Voice::Status);
        assert_eq!(show(count("Export 1/9"), cx), Voice::Quiet);
        assert_eq!(show(count("Export 2/9"), cx), Voice::Quiet);
        let done = ToastItem::new("export", ToastTone::Success, "Exported");
        assert_eq!(show(done, cx), Voice::Status);
        assert_eq!(show(count("Export 0/5"), cx), Voice::Status);
    }

    #[gpui::test]
    fn the_countdown_waits_while_the_keyboard_is_in_the_toasts(cx: &mut TestAppContext) {
        let (toasts, cx) = setup(cx);
        cx.update(|window, _| window.activate_window());
        let focus = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| toasts.update(cx, |host, cx| host.focus(window, cx)))
        };
        assert!(!focus(cx), "nothing to go to");
        toasts.update(cx, |host, cx| {
            host.push(ToastItem::new("one", ToastTone::Info, "One"), cx);
            host.push(ToastItem::new("two", ToastTone::Info, "Two"), cx);
        });
        draw(cx);
        assert!(focus(cx));
        draw(cx);
        cx.executor().advance_clock(Duration::from_secs(20));
        draw(cx);
        assert_eq!(cx.read(|cx| toasts.read(cx).visible_ids().len()), 2);

        cx.simulate_keystrokes("escape");
        draw(cx);
        cx.executor().advance_clock(Duration::from_millis(5200));
        draw(cx);
        assert!(cx.read(|cx| toasts.read(cx).is_empty()));
    }

    #[gpui::test]
    fn lifetimes_match_stable_and_hover_or_details_pause_expiry(cx: &mut TestAppContext) {
        let (toasts, visual) = setup(cx);
        let expired = Rc::new(Cell::new(0usize));
        let expired_clone = expired.clone();

        toasts.update(visual, |host, cx| {
            host.push(
                ToastItem::new("info", ToastTone::Info, "Saved")
                    .lifetime(ToastLifetime::Default)
                    .on_expire(move |_| expired_clone.set(expired_clone.get() + 1)),
                cx,
            );
            host.push(
                ToastItem::new("fail", ToastTone::Error, "Open failed")
                    .details("detail line")
                    .copy_text("Open failed\ndetail line")
                    .lifetime(ToastLifetime::Failure),
                cx,
            );
            host.push(
                ToastItem::new("recovery", ToastTone::Error, "Recovery failed")
                    .lifetime(ToastLifetime::Persistent),
                cx,
            );
        });

        // Hovering pauses all countdowns.
        visual.update(|_, cx| {
            toasts.update(cx, |host, cx| host.set_hovered_for_test(true, cx));
        });
        visual
            .background_executor
            .advance_clock(Duration::from_secs(6));
        visual.run_until_parked();
        visual.read(|cx| {
            let host = toasts.read(cx);
            assert!(host.contains("info"));
            assert!(host.contains("fail"));
            assert!(host.contains("recovery"));
        });

        // Unhover: 5 s default expires after 5 s; 10 s failure and persistent stay.
        visual.update(|_, cx| {
            toasts.update(cx, |host, cx| host.set_hovered_for_test(false, cx));
        });
        visual
            .background_executor
            .advance_clock(Duration::from_millis(5200));
        visual.run_until_parked();
        visual.read(|cx| {
            let host = toasts.read(cx);
            assert!(!host.contains("info"), "5 s default toast should expire");
            assert_eq!(expired.get(), 1);
            assert!(host.contains("fail"), "10 s failure toast should remain");
            assert!(host.contains("recovery"), "persistent toast should remain");
        });

        // Expanding details pauses the 10 s failure countdown.
        visual.update(|_, cx| {
            toasts.update(cx, |host, cx| host.toggle_details("fail", cx));
        });
        visual
            .background_executor
            .advance_clock(Duration::from_secs(10));
        visual.run_until_parked();
        visual.read(|cx| {
            assert!(toasts.read(cx).contains("fail"));
            assert!(toasts.read(cx).is_expanded("fail"));
        });

        // Collapsing resumes and lets the failure toast expire, while persistent stays.
        visual.update(|_, cx| {
            toasts.update(cx, |host, cx| host.toggle_details("fail", cx));
        });
        visual
            .background_executor
            .advance_clock(Duration::from_secs(6));
        visual.run_until_parked();
        visual.read(|cx| {
            let host = toasts.read(cx);
            assert!(!host.contains("fail"));
            assert!(
                host.contains("recovery"),
                "persistent stays until dismissed"
            );
        });
    }

    #[gpui::test]
    fn a_countdown_bar_shrinks_with_every_frame_and_rests_while_paused(cx: &mut TestAppContext) {
        const FRAME: Duration = Duration::from_millis(16);
        let (toasts, visual) = setup(cx);
        toasts.update(visual, |host, cx| {
            host.push(ToastItem::new("info", ToastTone::Info, "Saved"), cx);
        });
        visual.run_until_parked();
        // Frames asked for, and the width of the bar once they are drawn.
        let frame = |visual: &mut VisualTestContext| {
            visual.background_executor.advance_clock(FRAME);
            let asked = visual.update(|window, cx| window.simulate_next_frame(cx));
            visual.run_until_parked();
            let bar = visual.debug_bounds("toast-bar-info").unwrap();
            (asked, f32::from(bar.size.width))
        };
        let step = tokens::TOASTER_WIDTH * FRAME.as_secs_f32() / DEFAULT_LIFETIME.as_secs_f32();

        let mut before = frame(visual).1;
        for _ in 0..30 {
            let (_, width) = frame(visual);
            let moved = before - width;
            assert!((moved - step).abs() < 1., "moved {moved} of {step} px");
            before = width;
        }

        // Hovering between two ticks neither gives time back nor asks for frames.
        visual.update(|_, cx| toasts.update(cx, |host, cx| host.set_hovered(true, cx)));
        visual.run_until_parked();
        frame(visual);
        for _ in 0..10 {
            let (asked, width) = frame(visual);
            assert_eq!(asked, 0);
            assert!((before - width).abs() < 1., "{before} became {width}");
        }

        visual.update(|_, cx| toasts.update(cx, |host, cx| host.set_hovered(false, cx)));
        visual.run_until_parked();
        for _ in 0..30 {
            frame(visual);
        }
        let width = frame(visual).1;
        assert!((before - width - 31. * step).abs() < 2.);
    }

    #[gpui::test]
    fn queued_failures_fit_the_window_and_fill_a_dismissed_slot(cx: &mut TestAppContext) {
        let (toasts, visual) = setup(cx);
        visual.simulate_resize(gpui::size(px(1280.), px(800.)));
        toasts.update(visual, |host, cx| {
            for index in 0..5 {
                host.push(
                    ToastItem::new(index.to_string(), ToastTone::Error, "Failed to open file")
                        .description(
                            "Damaged.pdf: The file is damaged or is not a supported document.",
                        )
                        .details("Invalid PDF")
                        .copy_text("Invalid PDF")
                        .action(ToastAction::new("retry", "Retry", |_, _| {}).primary())
                        .lifetime(ToastLifetime::QueuedFailure),
                    cx,
                );
            }
        });
        visual.run_until_parked();
        for id in ["toast-0", "toast-1", "toast-2", "toast-3"] {
            let card = visual.debug_bounds(id).unwrap();
            assert!(card.origin.y >= px(0.) && card.bottom() <= px(800.));
        }
        assert!(visual.debug_bounds("toast-4").is_none());

        let first = visual.debug_bounds("toast-0").unwrap();
        visual.simulate_click(
            point(first.right() - px(29.), first.origin.y + px(24.)),
            gpui::Modifiers::none(),
        );
        visual.run_until_parked();
        assert!(visual.debug_bounds("toast-0").is_none());
        let next = visual.debug_bounds("toast-4").unwrap();
        assert!(next.origin.y >= px(0.) && next.bottom() <= px(800.));

        visual.simulate_resize(gpui::size(px(1280.), px(1100.)));
        toasts.update(visual, |host, cx| {
            host.push(
                ToastItem::new("5", ToastTone::Error, "Failed to open file")
                    .lifetime(ToastLifetime::QueuedFailure),
                cx,
            );
        });
        visual.run_until_parked();
        for id in ["toast-1", "toast-2", "toast-3", "toast-4", "toast-5"] {
            let card = visual.debug_bounds(id).unwrap();
            assert!(card.origin.y >= px(0.) && card.bottom() <= px(1100.));
        }
    }

    #[gpui::test]
    fn queued_failures_keep_their_full_lifetime_until_shown(cx: &mut TestAppContext) {
        let (toasts, visual) = setup(cx);
        visual.simulate_resize(gpui::size(px(1280.), px(1100.)));
        toasts.update(visual, |host, cx| {
            for index in 0..20 {
                host.push(
                    ToastItem::new(index.to_string(), ToastTone::Error, "Open failed")
                        .lifetime(ToastLifetime::QueuedFailure),
                    cx,
                );
            }
            assert_eq!(host.dismissible_count(), 20);
        });
        visual.run_until_parked();
        visual.background_executor.advance_clock(FAILURE_LIFETIME);
        visual.run_until_parked();
        visual.update(|window, cx| {
            toasts.update(cx, |host, cx| {
                assert_eq!(host.dismissible_count(), 15);
                assert_eq!(host.remaining("5"), Some(FAILURE_LIFETIME));
                assert_eq!(host.dismiss_all(window, cx), 15);
            });
        });
    }

    #[gpui::test]
    fn copy_writes_clipboard_and_keeps_duration_while_dismiss_all_runs_callbacks(
        cx: &mut TestAppContext,
    ) {
        let (toasts, visual) = setup(cx);
        let dismissed = Rc::new(Cell::new(0usize));
        let d1 = dismissed.clone();
        let d2 = dismissed.clone();

        toasts.update(visual, |host, cx| {
            host.push(
                ToastItem::new("fail", ToastTone::Error, "Render failed")
                    .details("corrupt stream")
                    .copy_text("Render failed\ncorrupt stream")
                    .lifetime(ToastLifetime::Failure)
                    .on_dismiss(move |_, _| d1.set(d1.get() + 1)),
                cx,
            );
            host.push(
                ToastItem::new("kept", ToastTone::Warning, "Original kept")
                    .lifetime(ToastLifetime::Persistent)
                    .on_dismiss(move |_, _| d2.set(d2.get() + 1)),
                cx,
            );
            host.push(
                ToastItem::new("progress", ToastTone::Info, "Running OCR")
                    .lifetime(ToastLifetime::Persistent)
                    .dismissible(false),
                cx,
            );
        });

        // Copy details writes clipboard and keeps remaining duration.
        let before = visual.read(|cx| toasts.read(cx).remaining("fail"));
        visual.update(|_, cx| {
            toasts.update(cx, |host, cx| host.copy_toast("fail", cx));
        });
        visual.read(|cx| {
            assert_eq!(
                cx.read_from_clipboard().and_then(|item| item.text()),
                Some("Render failed\ncorrupt stream".to_owned())
            );
            assert!(toasts.read(cx).is_copied("fail"));
            assert_eq!(toasts.read(cx).remaining("fail"), before);
            assert_eq!(toasts.read(cx).dismissible_count(), 2);
        });

        // Dismiss all invokes on_dismiss on every dismissible toast and keeps non-dismissible.
        let count =
            visual.update(|window, cx| toasts.update(cx, |host, cx| host.dismiss_all(window, cx)));
        assert_eq!(count, 2);
        assert_eq!(dismissed.get(), 2);
        visual.read(|cx| {
            assert_eq!(toasts.read(cx).ids(), vec![SharedString::from("progress")]);
        });
    }

    #[gpui::test]
    fn success_revision_restarts_countdown_in_place_and_dismissed_receipt_does_not_revive(
        cx: &mut TestAppContext,
    ) {
        let (toasts, visual) = setup(cx);
        let show = |revision, visual: &mut VisualTestContext| {
            toasts.update(visual, |host, cx| {
                host.sync_group(
                    "viewer",
                    vec![
                        ToastItem::new("success", ToastTone::Success, "Copied").revision(revision),
                    ],
                    cx,
                );
            });
            visual.run_until_parked();
        };
        show(1, visual);
        let card = visual.debug_bounds("toast-success").unwrap();
        visual
            .background_executor
            .advance_clock(Duration::from_secs(1));
        visual.run_until_parked();
        let before = visual.read(|cx| toasts.read(cx).remaining("success").unwrap());
        assert!(before < DEFAULT_LIFETIME);
        show(1, visual);
        assert_eq!(
            visual.read(|cx| toasts.read(cx).remaining("success")),
            Some(before)
        );
        show(2, visual);
        assert_eq!(
            visual.read(|cx| toasts.read(cx).remaining("success")),
            Some(DEFAULT_LIFETIME)
        );
        assert_eq!(visual.debug_bounds("toast-success"), Some(card));
        assert_eq!(
            visual.read(|cx| toasts.read(cx).ids()),
            vec![SharedString::from("success")]
        );
        visual
            .update(|window, cx| toasts.update(cx, |host, cx| host.dismiss("success", window, cx)));
        show(2, visual);
        assert!(visual.debug_bounds("toast-success").is_none());
        show(3, visual);
        assert!(visual.debug_bounds("toast-success").is_some());
    }

    #[gpui::test]
    fn sync_group_deduplicates_retires_dismissed_and_reopens_on_change(cx: &mut TestAppContext) {
        let (toasts, visual) = setup(cx);

        toasts.update(visual, |host, cx| {
            host.sync_group(
                "viewer",
                vec![ToastItem::new("g08", ToastTone::Error, "Page 1 failed")],
                cx,
            );
        });
        visual.read(|cx| assert_eq!(toasts.read(cx).ids(), vec![SharedString::from("g08")]));

        // Dismissing retires this exact signature so a re-sync does not immediately reopen it.
        visual.update(|window, cx| {
            toasts.update(cx, |host, cx| host.dismiss("g08", window, cx));
        });
        toasts.update(visual, |host, cx| {
            host.sync_group(
                "viewer",
                vec![ToastItem::new("g08", ToastTone::Error, "Page 1 failed")],
                cx,
            );
        });
        visual.read(|cx| assert!(!toasts.read(cx).contains("g08")));

        // A changed message reopens the toast.
        toasts.update(visual, |host, cx| {
            host.sync_group(
                "viewer",
                vec![ToastItem::new("g08", ToastTone::Error, "Page 2 failed")],
                cx,
            );
        });
        visual.read(|cx| assert!(toasts.read(cx).contains("g08")));
    }

    #[gpui::test]
    fn renders_cleanly_in_light_and_dark_themes(cx: &mut TestAppContext) {
        let (toasts, visual) = setup(cx);
        let retried = Rc::new(Cell::new(false));
        let r = retried.clone();
        toasts.update(visual, |host, cx| {
            host.push(
                ToastItem::new("open", ToastTone::Error, "Could not open file")
                    .description("Permission denied")
                    .details("/synthetic/test.pdf\nPermission denied")
                    .copy_text("Could not open file\n/synthetic/test.pdf\nPermission denied")
                    .action(ToastAction::new("retry", "Retry", move |_, _| r.set(true)).primary()),
                cx,
            );
            host.push(
                ToastItem::new("kept", ToastTone::Warning, "Original file kept")
                    .lifetime(ToastLifetime::Persistent),
                cx,
            );
        });
        visual.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        visual.update(|_, cx| {
            cx.update_global::<Settings, _>(|settings, _| settings.active.dark = true);
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        assert!(!retried.get());
    }

    #[test]
    fn error_toast_drops_details_equal_to_title_or_description() {
        let same_as_title = ToastItem::error(
            "same-title",
            "Update failed",
            Option::<&str>::None,
            Some("Update failed"),
        );
        assert!(same_as_title.details.is_none());
        assert!(same_as_title.copy_text.is_none());

        let same_as_desc = ToastItem::error(
            "same-desc",
            "Update failed",
            Some("Could not check for updates"),
            Some("  Could not check for updates  "),
        );
        assert!(same_as_desc.details.is_none());
        assert!(same_as_desc.copy_text.is_none());

        let via_builder = ToastItem::new("builder", ToastTone::Error, "Open failed")
            .description("Permission denied")
            .details("Permission denied");
        assert!(via_builder.details.is_none());

        let with_reason = ToastItem::error(
            "real-reason",
            "Update failed",
            Some("Could not check for updates"),
            Some("update service unavailable: TLS handshake failed"),
        );
        assert_eq!(
            with_reason.details.as_deref(),
            Some("update service unavailable: TLS handshake failed")
        );
        assert_eq!(
            with_reason.copy_text.as_deref(),
            Some(
                "Update failed\nCould not check for updates\nupdate service unavailable: TLS handshake failed"
            )
        );
    }

    #[gpui::test]
    fn a_failure_in_a_background_tab_waits_until_it_is_seen(cx: &mut TestAppContext) {
        let (toasts, visual) = setup(cx);
        let sync = |visible: bool, visual: &mut gpui::VisualTestContext| {
            toasts.update(visual, |host, cx| {
                let item = ToastItem::new("export-tabA", ToastTone::Error, "Export failed")
                    .lifetime(ToastLifetime::Failure)
                    .visible(visible);
                host.sync_group("viewer", vec![item], cx);
            });
        };
        sync(false, visual);
        visual
            .background_executor
            .advance_clock(FAILURE_LIFETIME * 3);
        visual.run_until_parked();
        sync(true, visual);
        visual.read(|cx| {
            assert_eq!(toasts.read(cx).visible_ids(), ["export-tabA"]);
            assert_eq!(
                toasts.read(cx).remaining("export-tabA"),
                Some(FAILURE_LIFETIME)
            );
        });
        // Seen once, it runs out even when its tab is hidden again.
        sync(false, visual);
        for _ in 0..3 {
            visual.background_executor.advance_clock(FAILURE_LIFETIME);
            visual.run_until_parked();
        }
        sync(true, visual);
        visual.read(|cx| assert!(!toasts.read(cx).contains("export-tabA")));
    }

    #[gpui::test]
    fn hidden_tab_toasts_keep_ticking_never_restart_and_never_revive_on_return(
        cx: &mut TestAppContext,
    ) {
        let (toasts, visual) = setup(cx);
        let expired = Rc::new(Cell::new(0usize));
        let make = |visible: bool, revision: u64| {
            let exp = expired.clone();
            ToastItem::new("export-tabA", ToastTone::Success, "DOCX saved")
                .lifetime(ToastLifetime::SavedFile)
                .revision(revision)
                .visible(visible)
                .on_expire(move |_| exp.set(exp.get() + 1))
        };

        // Tab A is active with an 8 s saved-file toast.
        toasts.update(visual, |host, cx| {
            host.sync_group("viewer", vec![make(true, 1)], cx);
        });
        visual
            .background_executor
            .advance_clock(Duration::from_secs(3));
        visual.run_until_parked();
        let after_3s = visual.read(|cx| toasts.read(cx).remaining("export-tabA").unwrap());
        assert!(
            after_3s <= Duration::from_millis(5200),
            "expected ~5s left, got {after_3s:?}"
        );

        // Switch to Tab B: Tab A's toast becomes hidden while staying in the group.
        toasts.update(visual, |host, cx| {
            host.sync_group("viewer", vec![make(false, 1)], cx);
        });
        visual.read(|cx| {
            assert!(toasts.read(cx).visible_ids().is_empty());
            assert!(toasts.read(cx).is_empty());
        });

        // 2 more seconds pass while hidden -> returning to Tab A must NOT restart the countdown.
        visual
            .background_executor
            .advance_clock(Duration::from_secs(2));
        visual.run_until_parked();
        toasts.update(visual, |host, cx| {
            host.sync_group("viewer", vec![make(true, 1)], cx);
        });
        let after_return = visual.read(|cx| toasts.read(cx).remaining("export-tabA").unwrap());
        assert!(
            after_return < after_3s,
            "returning to tab must keep ticking, not restart: before={after_3s:?}, after={after_return:?}"
        );

        // Let it expire, switch away and back: must NEVER revive for revision 1.
        visual
            .background_executor
            .advance_clock(Duration::from_secs(4));
        visual.run_until_parked();
        assert_eq!(expired.get(), 1);
        for visible in [false, true] {
            toasts.update(visual, |host, cx| {
                host.sync_group("viewer", vec![make(visible, 1)], cx);
            });
        }
        visual.read(|cx| assert!(!toasts.read(cx).contains("export-tabA")));

        // A NEW outcome (revision 2) with the exact same wording DOES show.
        toasts.update(visual, |host, cx| {
            host.sync_group("viewer", vec![make(true, 2)], cx);
        });
        visual.read(|cx| assert!(toasts.read(cx).contains("export-tabA")));
    }

    #[gpui::test]
    fn language_change_keeps_remaining_time_and_does_not_revive_dismissed_toasts(
        cx: &mut TestAppContext,
    ) {
        let (toasts, visual) = setup(cx);
        toasts.update(visual, |host, cx| {
            host.sync_group(
                "viewer",
                vec![
                    ToastItem::new("active", ToastTone::Success, "DOCX saved")
                        .lifetime(ToastLifetime::SavedFile),
                    ToastItem::new("dismissed", ToastTone::Warning, "Notice")
                        .lifetime(ToastLifetime::Persistent),
                ],
                cx,
            );
        });
        visual
            .background_executor
            .advance_clock(Duration::from_secs(3));
        visual.run_until_parked();
        visual.update(|window, cx| {
            toasts.update(cx, |host, cx| {
                assert!(host.dismiss("dismissed", window, cx));
            });
        });
        let remaining_before = visual.read(|cx| toasts.read(cx).remaining("active").unwrap());

        // Switch UI language to Russian and re-sync with translated text.
        visual.update(|_, cx| {
            cx.update_global::<Settings, _>(|settings, _| {
                settings.active.strings =
                    crate::shell::catalog::Strings::new(crate::shell::catalog::language("ru"));
            });
            toasts.update(cx, |host, cx| {
                host.sync_group(
                    "viewer",
                    vec![
                        ToastItem::new("active", ToastTone::Success, "DOCX сохранён")
                            .lifetime(ToastLifetime::SavedFile),
                        ToastItem::new("dismissed", ToastTone::Warning, "Уведомление")
                            .lifetime(ToastLifetime::Persistent),
                    ],
                    cx,
                );
            });
        });
        visual.read(|cx| {
            let host = toasts.read(cx);
            assert!(
                !host.contains("dismissed"),
                "dismissed toast must not revive on language change"
            );
            assert_eq!(
                host.item_for_test("active").unwrap().title.as_ref(),
                "DOCX сохранён"
            );
            assert_eq!(
                host.remaining("active"),
                Some(remaining_before),
                "language change must not restart active countdown"
            );
        });
    }

    #[gpui::test]
    fn new_success_during_language_change_restarts_and_revives_its_receipt(
        cx: &mut TestAppContext,
    ) {
        let (toasts, visual) = setup(cx);
        let items = |title: &str, revision| {
            vec![
                ToastItem::new("active", ToastTone::Success, title.to_owned()).revision(revision),
                ToastItem::new("dismissed", ToastTone::Success, title.to_owned())
                    .revision(revision),
            ]
        };
        toasts.update(visual, |host, cx| {
            host.sync_group("viewer", items("Copied", 1), cx)
        });
        visual
            .background_executor
            .advance_clock(Duration::from_secs(1));
        visual.run_until_parked();
        visual.update(|window, cx| {
            toasts.update(cx, |host, cx| {
                assert!(host.remaining("active").unwrap() < DEFAULT_LIFETIME);
                assert!(host.dismiss("dismissed", window, cx));
            })
        });
        visual.update(|_, cx| {
            cx.update_global::<Settings, _>(|settings, _| {
                settings.active.strings =
                    crate::shell::catalog::Strings::new(crate::shell::catalog::language("ru"));
            });
            toasts.update(cx, |host, cx| {
                host.sync_group("viewer", items("Скопировано", 2), cx)
            });
        });
        visual.read(|cx| {
            let host = toasts.read(cx);
            for id in ["active", "dismissed"] {
                assert_eq!(host.remaining(id), Some(DEFAULT_LIFETIME));
                assert_eq!(host.item_for_test(id).unwrap().revision, Some(2));
            }
        });
    }

    #[gpui::test]
    fn transfer_carryover_preserves_remaining_time_and_retired_toasts_across_windows(
        cx: &mut TestAppContext,
    ) {
        let (source, visual) = setup(cx);
        let dest = visual.update(|_, cx| ToastHost::new(test_labels(), cx));

        source.update(visual, |host, cx| {
            host.sync_group(
                "viewer",
                vec![
                    ToastItem::new("ocr-1", ToastTone::Success, "OCR complete")
                        .lifetime(ToastLifetime::Default)
                        .revision(1),
                    ToastItem::new("viewer-recovery-1", ToastTone::Error, "Recovery failed")
                        .lifetime(ToastLifetime::Persistent),
                ],
                cx,
            );
        });
        visual
            .background_executor
            .advance_clock(Duration::from_secs(2));
        visual.run_until_parked();
        visual.update(|window, cx| {
            source.update(cx, |host, cx| {
                assert!(host.dismiss("viewer-recovery-1", window, cx));
            });
        });

        let ids: HashSet<SharedString> = ["ocr-1".into(), "viewer-recovery-1".into()]
            .into_iter()
            .collect();
        let remaining_before = visual.read(|cx| source.read(cx).remaining("ocr-1").unwrap());
        let carryover = visual.read(|cx| source.read(cx).snapshot_group_state("viewer", &ids));

        dest.update(visual, |host, cx| {
            host.import_group_state("viewer", carryover);
            host.sync_group(
                "viewer",
                vec![
                    ToastItem::new("ocr-1", ToastTone::Success, "OCR complete")
                        .lifetime(ToastLifetime::Default)
                        .revision(1),
                    ToastItem::new("viewer-recovery-1", ToastTone::Error, "Recovery failed")
                        .lifetime(ToastLifetime::Persistent),
                ],
                cx,
            );
        });

        visual.read(|cx| {
            let host = dest.read(cx);
            assert!(
                !host.contains("viewer-recovery-1"),
                "dismissed toast must not revive in destination window"
            );
            assert_eq!(
                host.remaining("ocr-1"),
                Some(remaining_before),
                "active toast must keep remaining duration in destination window"
            );
        });
    }

    #[gpui::test]
    fn wait_for_active_window_pauses_only_that_toast_until_activation(
        cx: &mut gpui::TestAppContext,
    ) {
        let host = cx.update(|cx| ToastHost::new(test_labels(), cx));
        host.update(cx, |host, cx| {
            host.set_window_active(false, cx);
            host.push(
                ToastItem::new("external-failure", ToastTone::Error, "Could not open")
                    .lifetime(ToastLifetime::QueuedFailure)
                    .wait_for_active_window(true),
                cx,
            );
            host.push(
                ToastItem::new("regular-failure", ToastTone::Error, "Ordinary error")
                    .lifetime(ToastLifetime::Failure),
                cx,
            );
        });
        cx.executor()
            .advance_clock(FAILURE_LIFETIME + Duration::from_secs(2));
        cx.run_until_parked();
        cx.read(|cx| {
            let host = host.read(cx);
            assert!(!host.contains("regular-failure"));
            assert!(host.contains("external-failure"));
            assert_eq!(host.remaining("external-failure"), Some(FAILURE_LIFETIME));
        });

        host.update(cx, |host, cx| host.set_window_active(true, cx));
        cx.executor()
            .advance_clock(FAILURE_LIFETIME - Duration::from_secs(1));
        cx.run_until_parked();
        assert!(cx.read(|cx| host.read(cx).contains("external-failure")));

        cx.executor().advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
        assert!(!cx.read(|cx| host.read(cx).contains("external-failure")));
    }

    #[gpui::test]
    fn error_details_toggle_is_keyboard_accessible_and_progress_bar_is_scaled_with_role(
        cx: &mut TestAppContext,
    ) {
        let (toasts, visual) = setup(cx);
        visual.simulate_accessibility_activation();
        visual.update(|window, _| window.activate_window());
        toasts.update(visual, |host, cx| {
            host.push(
                ToastItem::new("err", ToastTone::Error, "Save failed")
                    .details("Disk full on /tmp/out.pdf"),
                cx,
            );
            let mut progress = ToastItem::new("prog", ToastTone::Info, "Exporting")
                .lifetime(ToastLifetime::Persistent);
            progress.progress_percent = Some(42);
            host.push(progress, cx);
        });
        draw(visual);

        let expanded_aria = |visual: &mut VisualTestContext| {
            visual.update(|window, _| {
                crate::ui::a11y_nodes(window)
                    .values()
                    .find(|n| {
                        n["aria"]["role"] == "Button" && n["aria"]["label"] == "Technical details"
                    })
                    .and_then(|n| n["aria"]["expanded"].as_bool())
            })
        };
        assert_eq!(expanded_aria(visual), Some(false));

        // Focus toast stack (F8), Tab to Details toggle, press Space to open and Enter to close.
        assert!(visual.update(|window, cx| toasts.update(cx, |host, cx| host.focus(window, cx))));
        draw(visual);
        visual.update(|window, cx| window.focus_next(cx));
        draw(visual);
        let press_key = |visual: &mut VisualTestContext, key: &'static str| {
            let keystroke = gpui::Keystroke::parse(key).unwrap();
            visual.simulate_event(KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            visual.simulate_event(gpui::KeyUpEvent { keystroke });
            draw(visual);
        };
        press_key(visual, "space");
        assert!(
            visual.read(|cx| toasts.read(cx).is_expanded("err")),
            "Space on Tab-focused Details toggle must expand details"
        );
        assert_eq!(expanded_aria(visual), Some(true));
        press_key(visual, "enter");
        assert!(
            !visual.read(|cx| toasts.read(cx).is_expanded("err")),
            "Enter on Tab-focused Details toggle must collapse details"
        );
        assert_eq!(expanded_aria(visual), Some(false));

        // Determinate progress bar exposes ProgressIndicator role and scales with text scale.
        visual.update(|window, _| {
            let nodes = crate::ui::a11y_nodes(window);
            let prog = nodes
                .values()
                .find(|n| {
                    n["aria"]["role"] == "ProgressIndicator" && n["aria"]["label"] == "Exporting"
                })
                .expect("progress toast must expose ProgressIndicator");
            assert_eq!(prog["aria"]["numeric_value"].as_f64(), Some(42.0));
        });
        let h_base = f32::from(
            visual
                .debug_bounds("toast-progress-prog")
                .unwrap()
                .size
                .height,
        );
        visual.update(|_, cx| {
            let mut look = Look::of(cx);
            look.size = evb_ui::look::Size::Fixed(1.5);
            cx.set_global(look);
        });
        draw(visual);
        let h_large = f32::from(
            visual
                .debug_bounds("toast-progress-prog")
                .unwrap()
                .size
                .height,
        );
        assert!(
            h_large > h_base,
            "toast progress bar height must scale with interface size ({h_base} -> {h_large})"
        );
    }
}
