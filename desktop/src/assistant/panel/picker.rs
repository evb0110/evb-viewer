//! Model, effort, speed, and favorites picker inside the assistant panel,
//! matching Stable's `AssistantProviderModelPicker`, `AssistantModelPickerContent`,
//! `AssistantModelEffortColumn`, and `assistantModelPicker.ts`.
//!
//! Mounted inside the shared `ui::Popover` (`PopoverSide::Top`, `PopoverAlign::Start`)
//! so opening, outside-click dismissal, Escape focus restoration, and window
//! clamping share one implementation across Next.
use super::{
    provider_icon::{instance_badge, render_provider_icon},
    selected_instance, sign_in_needed, text,
};
use crate::ui::{ControlStates as _, Held};
use crate::{
    assistant::{
        chat::DocumentTab,
        models::{self, Model},
        providers::Instance,
        runtime::{self, Assistant, Catalog},
    },
    shell::{
        settings::Settings,
        status::{Message as _, Voice},
        theme::{KeyboardControl, Theme},
    },
    ui::{self, Popover, PopoverAlign, PopoverSide, TooltipExt as _, popover, tokens},
};
use accesskit::Toggled;
use gpui::{
    AnyElement, App, ClickEvent, Entity, FocusHandle, Focusable, Hsla, KeyDownEvent, Keystroke,
    MouseButton, MouseMoveEvent, Role as A11y, ScrollHandle, SharedString, Window, div, prelude::*,
    px, rgba, svg,
};
use std::collections::{HashMap, HashSet};

const FAVORITES_TAB: &str = "favorites";
const RAIL_WIDTH: f32 = 44.0;
const LIST_WIDTH: f32 = 360.0;
const EFFORT_WIDTH: f32 = 192.0;
const FOOTER_HEIGHT: f32 = 41.0;
const STACK_BREAKPOINT: f32 = 640.0;

/// Per-tab UI state for the model picker (tab selection, legacy fold toggles,
/// highlight cursor, scroll positions, and keyboard focus handles).
pub struct PickerState {
    pub chosen_tab: Option<String>,
    pub toggled_legacy: HashSet<String>,
    pub highlighted: Option<String>,
    pub list_scroll: ScrollHandle,
    pub effort_scroll: ScrollHandle,
    pub trigger_focus: FocusHandle,
    pub rail_focus: HashMap<String, FocusHandle>,
    pub effort_focus: Vec<FocusHandle>,
    pub speed_focus: [FocusHandle; 2],
}

impl PickerState {
    pub fn new(cx: &mut App) -> Self {
        Self {
            chosen_tab: None,
            toggled_legacy: HashSet::new(),
            highlighted: None,
            list_scroll: ScrollHandle::new(),
            effort_scroll: ScrollHandle::new(),
            trigger_focus: cx.focus_handle().tab_stop(true),
            rail_focus: HashMap::new(),
            effort_focus: Vec::new(),
            speed_focus: [
                cx.focus_handle().tab_stop(true),
                cx.focus_handle().tab_stop(true),
            ],
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct PickerItem {
    pub key: String,
    pub instance: Instance,
    pub model: Model,
    pub is_favorite: bool,
    pub badge: String,
}

#[derive(Clone, Debug)]
pub(super) enum PickerRow {
    Model(Box<PickerItem>),
    More {
        key: String,
        instance_id: String,
        expanded: bool,
    },
}

impl PickerRow {
    pub(super) fn key(&self) -> &str {
        match self {
            Self::Model(item) => &item.key,
            Self::More { key, .. } => key,
        }
    }
}

pub(super) fn model_picker_key(instance_id: &str, model_id: &str) -> String {
    format!("{instance_id}\0{model_id}")
}

fn normalize_query(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Adapted from T3 Code `packages/shared/src/searchRanking.ts` (`scoreSubsequence`), MIT.
fn score_subsequence(value: &str, query: &str) -> Option<i32> {
    let mut query_chars = query.chars().peekable();
    let mut first: Option<usize> = None;
    let mut matched = 0usize;
    let query_len = query.chars().count();
    for (index, ch) in value.chars().enumerate() {
        if query_chars.peek() != Some(&ch) {
            continue;
        }
        if first.is_none() {
            first = Some(index);
        }
        query_chars.next();
        matched += 1;
        if matched == query_len {
            let span = index - first.unwrap_or(index) + 1;
            return Some(4 * (span.saturating_sub(query_len)) as i32);
        }
    }
    None
}

fn score_token(field: &str, token: &str, base: i32) -> Option<i32> {
    if field.is_empty() || token.is_empty() {
        return None;
    }
    if field == token {
        return Some(base);
    }
    if field.starts_with(token) {
        return Some(base + 2);
    }
    for marker in [' ', '-', '_', '/'] {
        let mut needle = String::with_capacity(token.len() + 1);
        needle.push(marker);
        needle.push_str(token);
        if field.contains(&needle) {
            return Some(base + 4);
        }
    }
    if field.contains(token) {
        return Some(base + 6);
    }
    if token.chars().count() >= 3
        && let Some(fuzzy) = score_subsequence(field, token)
    {
        return Some(base + 100 + fuzzy);
    }
    None
}

/// Adapted from T3 Code `packages/client-runtime/src/modelSearch.ts` (`scoreModelSearch`), MIT.
fn score_model_search(item: &PickerItem, tokens: &[&str], joined: &str) -> Option<i32> {
    let name = normalize_query(&item.model.label);
    let model_id = normalize_query(&item.model.id);
    if joined == name || joined == model_id {
        return Some(-1000);
    }
    let driver = item.instance.driver.id().to_owned();
    let instance_label = normalize_query(&item.instance.label());
    let maker_label = normalize_query(&crate::assistant::providers::maker_label(&item.instance));
    let combined = normalize_query(&format!(
        "{} {} {} {} {}",
        item.model.label,
        item.model.id,
        driver,
        item.instance.label(),
        maker_label
    ));
    let fields = [
        name.as_str(),
        model_id.as_str(),
        driver.as_str(),
        instance_label.as_str(),
        combined.as_str(),
    ];
    let mut score = 0i32;
    for token in tokens {
        let mut best: Option<i32> = None;
        for (index, field) in fields.iter().enumerate() {
            if let Some(value) = score_token(field, token, (index as i32) * 10) {
                best = Some(best.map_or(value, |cur| cur.min(value)));
            }
        }
        score += best?;
    }
    Some(if item.is_favorite { score - 24 } else { score })
}

/// Cross-provider fuzzy ranking matching Stable's `rankModelSearch`.
pub(super) fn rank_model_search(items: &[PickerItem], query: &str) -> Vec<PickerItem> {
    let normalized = normalize_query(query);
    let tokens: Vec<&str> = normalized.split_whitespace().collect();
    let mut scored: Vec<(i32, usize, PickerItem)> = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        let score = if tokens.is_empty() {
            Some(0)
        } else {
            score_model_search(item, &tokens, &normalized)
        };
        if let Some(score) = score {
            scored.push((score, idx, item.clone()));
        }
    }
    scored.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| b.2.is_favorite.cmp(&a.2.is_favorite))
            .then_with(|| a.1.cmp(&b.1))
    });
    scored.into_iter().map(|(_, _, item)| item).collect()
}

/// `⌘1`..`⌘9` on macOS, `Ctrl+1`..`Ctrl+9` elsewhere, for the first nine rows.
pub(super) fn model_jump_label(index: usize) -> Option<String> {
    if index > 8 {
        return None;
    }
    Some(if cfg!(target_os = "macos") {
        format!("⌘{}", index + 1)
    } else {
        format!("Ctrl+{}", index + 1)
    })
}

/// Parses `⌘1`..`⌘9` (macOS) or `Ctrl+1`..`Ctrl+9` (Linux/Windows) into row index `0..9`.
pub(super) fn model_jump_index(keystroke: &Keystroke) -> Option<usize> {
    let mods = &keystroke.modifiers;
    let primary_only = if cfg!(target_os = "macos") {
        mods.platform && !mods.control && !mods.alt && !mods.shift
    } else {
        mods.control && !mods.platform && !mods.alt && !mods.shift
    };
    if !primary_only {
        return None;
    }
    let bytes = keystroke.key.as_bytes();
    if bytes.len() == 1 && (b'1'..=b'9').contains(&bytes[0]) {
        Some((bytes[0] - b'1') as usize)
    } else {
        None
    }
}

fn effort_name(level: &models::Effort, cx: &App) -> String {
    let key = match level.id.as_str() {
        "none" => "assistant.effortNone",
        "off" => "assistant.effortOff",
        "minimal" => "assistant.effortMinimal",
        "low" => "assistant.effortLow",
        "medium" => "assistant.effortMedium",
        "high" => "assistant.effortHigh",
        "xhigh" => "assistant.effortExtraHigh",
        "max" => "assistant.effortMax",
        _ => return level.label.clone(),
    };
    text(cx, key)
}

pub(super) fn model_supports_fast(model: &Model) -> bool {
    model
        .tiers
        .iter()
        .any(|tier| matches!(tier.as_str(), "fast" | "priority"))
}

struct PickerSnapshot {
    instances: Vec<Instance>,
    items: Vec<PickerItem>,
    active_key: Option<String>,
    tab: String,
    rows: Vec<PickerRow>,
    highlighted: Option<String>,
    selected_instance: Option<Instance>,
    selected_model: Option<Model>,
    selected_effort: String,
    selected_fast: bool,
    supports_fast: bool,
    is_searching: bool,
}

fn build_snapshot(owner: &DocumentTab, cx: &App) -> PickerSnapshot {
    let assistant = cx.global::<Assistant>();
    let all_instances = assistant.instances.clone().unwrap_or_default();
    let enabled_instances: Vec<Instance> = all_instances
        .iter()
        .filter(|i| i.enabled)
        .cloned()
        .collect();
    let mut items = Vec::new();
    for instance in &enabled_instances {
        let badge = instance_badge(instance, &all_instances);
        for model in runtime::catalog(instance, cx) {
            let key = model_picker_key(&instance.id, &model.id);
            let is_favorite = runtime::is_favorite(&instance.id, &model.id, cx);
            items.push(PickerItem {
                key,
                instance: instance.clone(),
                model,
                is_favorite,
                badge: badge.clone(),
            });
        }
    }

    let sel_instance = selected_instance(owner, cx);
    let (sel_model, sel_effort, sel_fast) = if let Some(ref inst) = sel_instance {
        let catalog = runtime::catalog(inst, cx);
        let choice = runtime::choice_for(owner, &inst.id, cx);
        let resolved = models::resolve(&catalog, &choice);
        let chosen = models::chosen(&catalog, &choice).cloned();
        let fast = choice.fast && chosen.as_ref().is_some_and(model_supports_fast);
        (chosen, resolved.effort.unwrap_or_default(), fast)
    } else {
        (None, String::new(), false)
    };
    let supports_fast = sel_model.as_ref().is_some_and(model_supports_fast);

    let active_key = sel_instance
        .as_ref()
        .zip(sel_model.as_ref())
        .map(|(inst, model)| model_picker_key(&inst.id, &model.id));

    let panel = assistant.panels.get(owner);
    let query = panel
        .map(|p| p.picker_search.read(cx).text().to_owned())
        .unwrap_or_default();
    let is_searching = !query.trim().is_empty();

    let chosen_tab = panel.and_then(|p| p.picker_state.chosen_tab.clone());
    let tab = chosen_tab.unwrap_or_else(|| {
        if items.iter().any(|item| item.is_favorite) {
            FAVORITES_TAB.to_owned()
        } else if let Some(ref inst) = sel_instance {
            inst.id.clone()
        } else if let Some(first) = enabled_instances.first() {
            first.id.clone()
        } else {
            FAVORITES_TAB.to_owned()
        }
    });

    let toggled_legacy = panel
        .map(|p| p.picker_state.toggled_legacy.clone())
        .unwrap_or_default();
    let active_item = active_key
        .as_ref()
        .and_then(|key| items.iter().find(|i| &i.key == key));

    let rows: Vec<PickerRow> = if is_searching {
        rank_model_search(&items, &query)
            .into_iter()
            .map(|item| PickerRow::Model(Box::new(item)))
            .collect()
    } else if tab == FAVORITES_TAB {
        items
            .iter()
            .filter(|item| item.is_favorite)
            .cloned()
            .map(|item| PickerRow::Model(Box::new(item)))
            .collect()
    } else {
        let mut favorites = Vec::new();
        let mut current = Vec::new();
        let mut legacy = Vec::new();
        for item in items.iter().filter(|item| item.instance.id == tab) {
            if item.is_favorite {
                favorites.push(item.clone());
            } else if item.model.is_legacy {
                legacy.push(item.clone());
            } else {
                current.push(item.clone());
            }
        }
        let mut out: Vec<PickerRow> = favorites
            .into_iter()
            .chain(current)
            .map(|item| PickerRow::Model(Box::new(item)))
            .collect();
        if !legacy.is_empty() {
            let holds_active = active_item.is_some_and(|item| {
                item.instance.id == tab && item.model.is_legacy && !item.is_favorite
            });
            let expanded = holds_active != toggled_legacy.contains(&tab);
            if expanded {
                out.extend(
                    legacy
                        .into_iter()
                        .map(|item| PickerRow::Model(Box::new(item))),
                );
            }
            out.push(PickerRow::More {
                key: format!("more:{tab}"),
                instance_id: tab.clone(),
                expanded,
            });
        }
        out
    };

    let chosen_highlight = panel.and_then(|p| p.picker_state.highlighted.clone());
    let highlighted = chosen_highlight
        .filter(|key| rows.iter().any(|row| row.key() == key))
        .or_else(|| {
            active_key
                .as_ref()
                .filter(|key| rows.iter().any(|row| row.key() == key.as_str()))
                .cloned()
        })
        .or_else(|| rows.first().map(|row| row.key().to_owned()));

    PickerSnapshot {
        instances: enabled_instances,
        items,
        active_key,
        tab,
        rows,
        highlighted,
        selected_instance: sel_instance,
        selected_model: sel_model,
        selected_effort: sel_effort,
        selected_fast: sel_fast,
        supports_fast,
        is_searching,
    }
}

pub(super) fn open_picker(owner: &DocumentTab, window: &mut Window, cx: &mut App) {
    runtime::load_instances(cx);
    runtime::probe_enabled(cx);
    let Some((popover_entity, search_field)) = cx
        .global_mut::<Assistant>()
        .panels
        .get_mut(owner)
        .map(|panel| {
            panel.picker_state.chosen_tab = None;
            panel.picker_state.highlighted = None;
            (panel.popover.clone(), panel.picker_search.clone())
        })
    else {
        return;
    };
    search_field.update(cx, |field, cx| {
        field.set_accessible_label(text(cx, "assistant.searchModels"));
        field.set_inline_text_layout(
            ui::font_px(cx, tokens::FONT_SIZE_SM).into(),
            ui::font_px(cx, tokens::CONTROL_LINE_HEIGHT_SM).into(),
            cx,
        );
        field.clear_text(cx);
    });
    popover_entity.update(cx, |pop, cx| pop.open(window, cx));
    let search_focus = search_field.read(cx).focus_handle(cx);
    // Focus the search field on the next frame after Popover paints its content subtree
    // so Popover's focus-out observer sees search_focus as a descendant.
    let defer_popover = popover_entity.clone();
    window.defer(cx, move |window, cx| {
        if defer_popover.read(cx).is_open() {
            window.focus(&search_focus, cx);
        }
    });
    runtime::trace(cx);
    cx.refresh_windows();
}

pub(super) fn close_picker(
    owner: &DocumentTab,
    restore_focus: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(popover_entity) = cx
        .global::<Assistant>()
        .panels
        .get(owner)
        .map(|panel| panel.popover.clone())
    else {
        return;
    };
    popover_entity.update(cx, |pop, cx| pop.close(restore_focus, window, cx));
    runtime::trace(cx);
    cx.refresh_windows();
}

pub(super) fn toggle_picker(owner: &DocumentTab, window: &mut Window, cx: &mut App) {
    let is_open = cx
        .global::<Assistant>()
        .panels
        .get(owner)
        .is_some_and(|panel| panel.popover.read(cx).is_open());
    if is_open {
        close_picker(owner, true, window, cx);
    } else {
        open_picker(owner, window, cx);
    }
}

pub(super) fn choose(owner: &DocumentTab, cx: &mut App, change: impl FnOnce(&mut models::Choice)) {
    let Some(instance) = runtime::selected_for(owner, cx) else {
        return;
    };
    runtime::update_choice(owner, &instance, cx, change);
}

/// Picking a model selects its provider instance, resolves effort/speed, keeps
/// the picker open, and moves keyboard focus into the effort column (matching Stable).
pub(super) fn pick_model(
    owner: &DocumentTab,
    instance_id: &str,
    model_id: &str,
    focus_effort: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let chosen = cx.global::<Assistant>().selected.as_deref() == Some(instance_id);
    if !chosen || runtime::selected_for(owner, cx).as_deref() != Some(instance_id) {
        runtime::select_instance(owner, instance_id.to_owned(), cx);
    }
    let prior = runtime::choice_for(owner, instance_id, cx);
    let catalog = cx
        .global::<Assistant>()
        .instances
        .as_ref()
        .and_then(|all| all.iter().find(|i| i.id == instance_id))
        .map(|inst| runtime::catalog(inst, cx))
        .unwrap_or_default();
    let candidate = models::Choice {
        model: Some(model_id.to_owned()),
        effort: prior.effort,
        fast: prior.fast,
    };
    let resolved = models::resolve(&catalog, &candidate);
    let chosen_model = models::chosen(&catalog, &candidate);
    let resolved_fast = candidate.fast && chosen_model.is_some_and(model_supports_fast);
    runtime::update_choice(owner, instance_id, cx, |choice| {
        choice.model = Some(model_id.to_owned());
        choice.effort = resolved.effort.clone();
        choice.fast = resolved_fast;
    });
    if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(owner) {
        panel.picker_state.highlighted = Some(model_picker_key(instance_id, model_id));
    }
    if focus_effort {
        focus_active_effort(owner, window, cx);
    }
    runtime::trace(cx);
    cx.refresh_windows();
}

fn focus_search(owner: &DocumentTab, window: &mut Window, cx: &mut App) {
    if let Some(field) = cx
        .global::<Assistant>()
        .panels
        .get(owner)
        .map(|p| p.picker_search.clone())
    {
        let focus = field.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    }
}

fn focus_active_effort(owner: &DocumentTab, window: &mut Window, cx: &mut App) {
    let snapshot = build_snapshot(owner, cx);
    let Some(efforts) = snapshot
        .selected_model
        .as_ref()
        .and_then(|m| m.efforts.as_ref())
        .filter(|e| !e.is_empty())
    else {
        return;
    };
    let target_idx = efforts
        .iter()
        .position(|e| e.id == snapshot.selected_effort)
        .unwrap_or(0);
    let handle = cx
        .global::<Assistant>()
        .panels
        .get(owner)
        .and_then(|p| p.picker_state.effort_focus.get(target_idx).cloned());
    if let Some(handle) = handle {
        window.focus(&handle, cx);
    }
}

fn focus_active_rail(owner: &DocumentTab, window: &mut Window, cx: &mut App) {
    let snapshot = build_snapshot(owner, cx);
    let handle = cx.global::<Assistant>().panels.get(owner).and_then(|p| {
        let tab = snapshot
            .instances
            .iter()
            .find(|i| i.id == snapshot.tab)
            .map_or(FAVORITES_TAB, |i| i.id.as_str());
        p.picker_state.rail_focus.get(tab).cloned()
    });
    if let Some(handle) = handle {
        window.focus(&handle, cx);
    }
}

fn select_tab(owner: &DocumentTab, tab_id: String, window: &mut Window, cx: &mut App) {
    let search_field = cx
        .global_mut::<Assistant>()
        .panels
        .get_mut(owner)
        .map(|panel| {
            panel.picker_state.chosen_tab = Some(tab_id);
            panel.picker_state.highlighted = None;
            panel.picker_search.clone()
        });
    if let Some(field) = search_field {
        field.update(cx, |f, cx| f.clear_text(cx));
        let focus = field.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    }
    cx.refresh_windows();
}

fn toggle_legacy(owner: &DocumentTab, instance_id: &str, cx: &mut App) {
    if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(owner)
        && !panel.picker_state.toggled_legacy.remove(instance_id)
    {
        panel
            .picker_state
            .toggled_legacy
            .insert(instance_id.to_owned());
    }
    cx.refresh_windows();
}

fn move_highlight(owner: &DocumentTab, step: isize, cx: &mut App) {
    let snapshot = build_snapshot(owner, cx);
    if snapshot.rows.is_empty() {
        return;
    }
    let current_idx = snapshot
        .highlighted
        .as_deref()
        .and_then(|key| snapshot.rows.iter().position(|r| r.key() == key))
        .unwrap_or(0);
    let next_idx = if step >= 0 {
        (current_idx + step as usize).min(snapshot.rows.len() - 1)
    } else {
        current_idx.saturating_sub(step.unsigned_abs())
    };
    let next_key = snapshot.rows[next_idx].key().to_owned();
    if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(owner) {
        panel.picker_state.highlighted = Some(next_key);
        panel.picker_state.list_scroll.scroll_to_item(next_idx);
    }
    cx.refresh_windows();
}

fn ensure_focus_handles(owner: &DocumentTab, snapshot: &PickerSnapshot, cx: &mut App) {
    let rail_keys: Vec<String> = std::iter::once(FAVORITES_TAB.to_owned())
        .chain(snapshot.instances.iter().map(|i| i.id.clone()))
        .collect();
    let effort_count = snapshot
        .selected_model
        .as_ref()
        .and_then(|m| m.efforts.as_ref())
        .map_or(0, Vec::len);
    let needed_rail: Vec<String> = {
        let Some(panel) = cx.global::<Assistant>().panels.get(owner) else {
            return;
        };
        rail_keys
            .into_iter()
            .filter(|k| !panel.picker_state.rail_focus.contains_key(k))
            .collect()
    };
    let existing_efforts = cx
        .global::<Assistant>()
        .panels
        .get(owner)
        .map_or(0, |p| p.picker_state.effort_focus.len());
    let new_rail: Vec<(String, FocusHandle)> = needed_rail
        .into_iter()
        .map(|k| (k, cx.focus_handle().tab_stop(true)))
        .collect();
    let extra_efforts: Vec<FocusHandle> = (existing_efforts..effort_count)
        .map(|_| cx.focus_handle().tab_stop(true))
        .collect();
    if let Some(panel) = cx.global_mut::<Assistant>().panels.get_mut(owner) {
        for (k, h) in new_rail {
            panel.picker_state.rail_focus.insert(k, h);
        }
        panel.picker_state.effort_focus.extend(extra_efforts);
    }
}

/// Renders the composer-footer model picker trigger wrapped in Track H's shared
/// `ui::Popover` opening upward (`PopoverSide::Top`, `PopoverAlign::Start`).
pub(super) fn render_picker_control(
    owner: &DocumentTab,
    popover_entity: &Entity<Popover>,
    theme: Theme,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let snapshot = build_snapshot(owner, cx);
    ensure_focus_handles(owner, &snapshot, cx);

    let is_open = popover_entity.read(cx).is_open();
    let dark = cx.global::<Settings>().active.dark;
    let palette = crate::ui::contrast::palette(dark);
    let all_instances = cx
        .global::<Assistant>()
        .instances
        .clone()
        .unwrap_or_default();
    let statuses = &cx.global::<Assistant>().statuses;
    let clear_name = |inst: &Instance| {
        crate::assistant::providers::clear_label(inst, &all_instances, statuses, false)
    };

    let effort_label = snapshot
        .selected_model
        .as_ref()
        .and_then(|m| m.efforts.as_ref())
        .and_then(|efforts| efforts.iter().find(|e| e.id == snapshot.selected_effort))
        .map(|e| effort_name(e, cx))
        .unwrap_or_default();

    let saved_model = snapshot
        .selected_instance
        .as_ref()
        .and_then(|inst| runtime::choice_for(owner, &inst.id, cx).model);
    let is_checking = snapshot.selected_instance.as_ref().is_some_and(|inst| {
        matches!(
            cx.global::<Assistant>().catalogs.get(&inst.id),
            None | Some(Catalog::Checking)
        )
    });

    // While checking with no resolved/saved model yet, show icon-only (matching Stable).
    let model_label = snapshot
        .selected_model
        .as_ref()
        .map(|m| m.label.clone())
        .or_else(|| saved_model.clone())
        .or_else(|| {
            if is_checking {
                Some(String::new())
            } else {
                snapshot.selected_instance.as_ref().map(clear_name)
            }
        })
        .unwrap_or_else(|| text(cx, "assistant.selectInstance"));

    let mut detail_parts = Vec::new();
    if let Some(ref inst) = snapshot.selected_instance {
        detail_parts.push(clear_name(inst));
    } else {
        detail_parts.push(text(cx, "assistant.selectInstance"));
    }
    if snapshot.selected_model.is_some() || saved_model.is_some() {
        detail_parts.push(model_label.clone());
    } else if is_checking {
        detail_parts.push(text(cx, "assistant.statusChecking"));
    }
    if !effort_label.is_empty() {
        detail_parts.push(effort_label.clone());
    }
    if snapshot.supports_fast {
        detail_parts.push(text(
            cx,
            if snapshot.selected_fast {
                "assistant.speedFast"
            } else {
                "assistant.speedStandard"
            },
        ));
    }
    let trigger_detail = detail_parts.join(" · ");

    let trigger_focus = cx
        .global::<Assistant>()
        .panels
        .get(owner)
        .map(|p| p.picker_state.trigger_focus.clone());

    let toggle_owner = owner.clone();
    let key_owner = owner.clone();
    let mut trigger = div()
        .id("assistant-model-picker-trigger")
        .debug_selector(|| "assistant-model-picker-trigger".to_owned())
        .role(A11y::Button)
        .aria_label(SharedString::from(trigger_detail.clone()))
        .aria_expanded(is_open)
        .when_some(trigger_focus, |el, fh| el.track_focus(&fh))
        .keyboard_control(theme)
        .flex()
        .items_center()
        .min_w_0()
        .max_w_full()
        .gap(px(tokens::SPACE_LG))
        .px(px(tokens::SPACE_3XL))
        .py(px(tokens::SPACE_SM))
        .rounded(px(tokens::RADIUS_2XL))
        .text_size(ui::font_px(cx, tokens::TEXT_SIZE_BODY))
        .text_color(theme.text)
        .control_states(theme.bar, if is_open { Held::Open } else { Held::Off })
        .on_click(move |_: &ClickEvent, window, cx| {
            toggle_picker(&toggle_owner, window, cx);
        })
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space")
                && !event.keystroke.modifiers.modified()
            {
                toggle_picker(&key_owner, window, cx);
                cx.stop_propagation();
            }
        });

    if let Some(ref inst) = snapshot.selected_instance {
        let badge = instance_badge(inst, &all_instances);
        trigger = trigger.child(render_provider_icon(
            inst.driver,
            &badge,
            inst.accent_color.as_deref(),
            16.0,
            theme,
        ));
    }
    if !model_label.is_empty() {
        trigger = trigger.child(
            div()
                .min_w_0()
                .truncate()
                .text_size(ui::font_px(cx, tokens::TEXT_SIZE_BODY))
                .text_color(theme.text)
                .child(model_label),
        );
    }
    if !effort_label.is_empty() || snapshot.selected_fast {
        let traits_color = if is_open { theme.text } else { theme.muted };
        trigger = trigger.child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(tokens::SPACE_LG))
                .text_color(traits_color)
                .when(!effort_label.is_empty(), |el| {
                    el.child(
                        div()
                            .text_size(ui::font_px(cx, tokens::TEXT_SIZE_BODY))
                            .child(effort_label),
                    )
                })
                .when(snapshot.selected_fast, |el| {
                    el.child(
                        svg()
                            .path("ph:lightning-fill")
                            .size(px(tokens::SPACE_9XL))
                            .flex_none()
                            .text_color(traits_color),
                    )
                }),
        );
    }

    let trigger_el = if is_open {
        trigger.into_any_element()
    } else {
        trigger
            .app_tooltip(SharedString::from(trigger_detail), "")
            .into_any_element()
    };

    let content_el = if is_open {
        render_picker_content(owner, &snapshot, &all_instances, palette, theme, window, cx)
    } else {
        div().into_any_element()
    };

    popover(
        popover_entity,
        "assistant-model-picker-popover",
        SharedString::from(text(cx, "assistant.model")),
        trigger_el,
        content_el,
        cx,
    )
    .side(PopoverSide::Top)
    .align(PopoverAlign::Start)
    .offset(px(6.0))
    .into_any_element()
}

fn provider_rail_tooltip(
    instance: &Instance,
    all_instances: &[Instance],
    has_models: bool,
    cx: &App,
) -> String {
    let assistant = cx.global::<Assistant>();
    let name = crate::assistant::providers::clear_label(
        instance,
        all_instances,
        &assistant.statuses,
        false,
    );
    if has_models {
        return name;
    }
    let catalog = assistant.catalogs.get(&instance.id);
    let signed_out = sign_in_needed(instance, cx);
    let strings = &cx.global::<Settings>().active.strings;
    let (state_key, detail) = match catalog {
        Some(Catalog::Checking) => ("assistant.stateChecking", None),
        _ if signed_out.is_some() => ("assistant.statusNotAuthenticated", signed_out),
        Some(c @ (Catalog::Blocked(_) | Catalog::Failed(_))) => {
            ("assistant.stateError", c.reason(instance, strings))
        }
        Some(Catalog::Ready(_)) => ("assistant.stateReady", None),
        None => ("assistant.stateChecking", None),
    };
    let state = text(cx, state_key);
    match detail {
        Some(msg) if !msg.is_empty() => format!("{name}: {state}. {msg}"),
        _ => format!("{name}: {state}"),
    }
}

fn render_picker_content(
    owner: &DocumentTab,
    snapshot: &PickerSnapshot,
    all_instances: &[Instance],
    palette: tokens::Palette,
    theme: Theme,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let viewport = ui::content_size(window);
    let viewport_w = f32::from(viewport.width).max(320.0);
    let viewport_h = f32::from(viewport.height).max(260.0);
    let stacked = viewport_w < STACK_BREAKPOINT;

    let max_width = (viewport_w - tokens::SPACE_16XL).max(280.0);
    // Stacked, the popup is as wide as its longest row, as Stable's is.
    let wide_width = (RAIL_WIDTH + LIST_WIDTH + EFFORT_WIDTH).min(max_width);
    let desired_body_h = if stacked {
        tokens::ASSISTANT_PICKER_STACKED_LIST_HEIGHT
            + tokens::ASSISTANT_PICKER_STACKED_EFFORT_HEIGHT
    } else {
        tokens::ASSISTANT_PICKER_HEIGHT
    };
    let max_total_h = (viewport_h - 96.0).max(220.0);
    let total_height =
        (desired_body_h + f32::from(ui::font_px(cx, FOOTER_HEIGHT))).min(max_total_h);

    let bg_rail = Hsla::from(rgba(palette.bg_muted)).opacity(0.30);
    let bg_column = Hsla::from(rgba(palette.bg_muted)).opacity(0.40);
    let bg_speed_track = Hsla::from(rgba(palette.bg_accented)).opacity(0.40);
    let warning_color: Hsla = rgba(palette.warning_ink).into();

    let panel = &cx.global::<Assistant>().panels[owner];
    let search_field = panel.picker_search.clone();
    let search_focused = search_field.read(cx).focus_handle(cx).is_focused(window);
    let search_empty =
        search_field.read(cx).text().is_empty() && !search_field.read(cx).is_composing();

    // ── Left Provider Rail ───────────────────────────────────────────────
    let show_rail = !snapshot.instances.is_empty();
    let enabled_rail_ids: Vec<String> = std::iter::once(FAVORITES_TAB.to_owned())
        .chain(snapshot.instances.iter().map(|inst| inst.id.clone()))
        .collect();

    let rail_el = if show_rail {
        let fav_selected = snapshot.tab == FAVORITES_TAB && !snapshot.is_searching;
        let fav_focus = panel.picker_state.rail_focus.get(FAVORITES_TAB).cloned();
        let fav_owner = owner.clone();
        let fav_key_owner = owner.clone();
        let mut rail = div()
            .id("assistant-picker-rail")
            .role(A11y::Toolbar)
            .aria_label(SharedString::from(text(cx, "assistant.providers")))
            .flex_none()
            .w(px(RAIL_WIDTH))
            .h_full()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(tokens::SPACE_SM))
            .p(px(tokens::SPACE_SM))
            .bg(bg_rail)
            .overflow_hidden()
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(px(36.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .id("assistant-rail-favorites")
                            .role(A11y::Button)
                            .aria_label(SharedString::from(text(cx, "assistant.favorites")))
                            .when_some(fav_focus, |el, fh| el.track_focus(&fh))
                            .keyboard_control(theme)
                            .size(px(36.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(tokens::RADIUS_MD))
                            .control_states(theme.raised, fav_selected)
                            .child(
                                svg()
                                    .path(if fav_selected {
                                        "ph:star-fill"
                                    } else {
                                        "ph:star"
                                    })
                                    .size(px(20.0))
                                    .text_color(if fav_selected {
                                        theme.primary
                                    } else {
                                        theme.text
                                    }),
                            )
                            .on_click(move |_: &ClickEvent, window, cx| {
                                select_tab(&fav_owner, FAVORITES_TAB.to_owned(), window, cx);
                            })
                            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                                if matches!(event.keystroke.key.as_str(), "enter" | "space")
                                    && !event.keystroke.modifiers.modified()
                                {
                                    select_tab(
                                        &fav_key_owner,
                                        FAVORITES_TAB.to_owned(),
                                        window,
                                        cx,
                                    );
                                    cx.stop_propagation();
                                }
                            })
                            .app_tooltip(SharedString::from(text(cx, "assistant.favorites")), ""),
                    ),
            )
            .child(div().w_full().h(px(1.0)).bg(theme.border));

        for (idx, inst) in snapshot.instances.iter().enumerate() {
            let has_models = snapshot
                .items
                .iter()
                .any(|item| item.instance.id == inst.id);
            let is_selected = snapshot.tab == inst.id && !snapshot.is_searching;
            let badge = instance_badge(inst, all_instances);
            let tooltip = provider_rail_tooltip(inst, all_instances, has_models, cx);
            let focus = panel.picker_state.rail_focus.get(&inst.id).cloned();
            let click_owner = owner.clone();
            let click_id = inst.id.clone();
            let key_owner = owner.clone();
            let key_id = inst.id.clone();

            rail = rail.child(
                div()
                    .relative()
                    .w_full()
                    .h(px(36.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .id(("assistant-rail-provider", idx))
                            .role(A11y::Button)
                            .aria_label(SharedString::from(tooltip.clone()))
                            .when_some(focus, |el, fh| el.track_focus(&fh))
                            .keyboard_control(theme)
                            .control_states(theme.raised, is_selected)
                            .on_click(move |_: &ClickEvent, window, cx| {
                                select_tab(&click_owner, click_id.clone(), window, cx);
                            })
                            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                                if matches!(event.keystroke.key.as_str(), "enter" | "space")
                                    && !event.keystroke.modifiers.modified()
                                {
                                    select_tab(&key_owner, key_id.clone(), window, cx);
                                    cx.stop_propagation();
                                }
                            })
                            .size(px(36.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(tokens::RADIUS_MD))
                            .child(render_provider_icon(
                                inst.driver,
                                &badge,
                                inst.accent_color.as_deref(),
                                18.0,
                                theme,
                            ))
                            .app_tooltip(SharedString::from(tooltip), ""),
                    ),
            );
        }

        let nav_owner = owner.clone();
        let nav_ids = enabled_rail_ids;
        Some(
            rail.on_key_down(move |event: &KeyDownEvent, window, cx| {
                if event.keystroke.modifiers.modified() {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "right" => {
                        focus_search(&nav_owner, window, cx);
                        cx.stop_propagation();
                    }
                    "down" | "up" => {
                        let current = nav_ids
                            .iter()
                            .position(|id| {
                                cx.global::<Assistant>()
                                    .panels
                                    .get(&nav_owner)
                                    .and_then(|p| p.picker_state.rail_focus.get(id))
                                    .is_some_and(|fh| fh.is_focused(window))
                            })
                            .unwrap_or(0);
                        let next = if event.keystroke.key.as_str() == "down" {
                            (current + 1).min(nav_ids.len().saturating_sub(1))
                        } else {
                            current.saturating_sub(1)
                        };
                        if let Some(target_id) = nav_ids.get(next)
                            && let Some(fh) = cx
                                .global::<Assistant>()
                                .panels
                                .get(&nav_owner)
                                .and_then(|p| p.picker_state.rail_focus.get(target_id).cloned())
                        {
                            window.focus(&fh, cx);
                            cx.stop_propagation();
                        }
                    }
                    _ => {}
                }
            })
            .into_any_element(),
        )
    } else {
        None
    };

    // ── Center List Column (Search + Model Rows) ─────────────────────────
    let search_focus_click = search_field.read(cx).focus_handle(cx);
    let search_key_owner = owner.clone();
    let up_owner = owner.clone();
    let down_owner = owner.clone();
    let enter_owner = owner.clone();
    let prev_owner = owner.clone();
    let up_field = search_field.clone();
    let down_field = search_field.clone();
    let enter_field = search_field.clone();
    let search_row = div()
        .id("assistant-picker-search")
        .flex_none()
        .flex()
        .items_center()
        .gap(px(tokens::SPACE_3XL))
        .mx(px(tokens::SPACE_9XL))
        .mt(px(tokens::SPACE_6XL))
        .pb(px(tokens::SPACE_LG))
        .border_b_1()
        .border_color(if search_focused {
            theme.primary
        } else {
            theme.border
        })
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            crate::ui::focus_on_press(&search_focus_click, window, cx);
        })
        .capture_action(move |_: &super::PanelPrevious, window, cx| {
            if show_rail {
                focus_active_rail(&prev_owner, window, cx);
            } else {
                close_picker(&prev_owner, true, window, cx);
            }
            cx.stop_propagation();
        })
        .capture_action(move |_: &crate::field::Down, _, cx| {
            if !down_field.read(cx).is_composing() {
                move_highlight(&down_owner, 1, cx);
                cx.stop_propagation();
            }
        })
        .capture_action(move |_: &crate::field::Up, _, cx| {
            if !up_field.read(cx).is_composing() {
                move_highlight(&up_owner, -1, cx);
                cx.stop_propagation();
            }
        })
        .on_action(move |_: &crate::field::CommitSearch, window, cx| {
            if enter_field.read(cx).is_composing() {
                return;
            }
            let snap = build_snapshot(&enter_owner, cx);
            if let Some(row) = snap
                .highlighted
                .as_deref()
                .and_then(|k| snap.rows.iter().find(|r| r.key() == k))
            {
                match row {
                    PickerRow::Model(item) => {
                        pick_model(
                            &enter_owner,
                            &item.instance.id,
                            &item.model.id,
                            true,
                            window,
                            cx,
                        );
                    }
                    PickerRow::More { instance_id, .. } => {
                        toggle_legacy(&enter_owner, instance_id, cx);
                    }
                }
            }
            cx.stop_propagation();
        })
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            let mods = &event.keystroke.modifiers;
            let plain = !mods.alt && !mods.control && !mods.platform;
            match event.keystroke.key.as_str() {
                "left" if plain && !mods.shift => {
                    let empty = cx
                        .global::<Assistant>()
                        .panels
                        .get(&search_key_owner)
                        .is_some_and(|p| p.picker_search.read(cx).text().is_empty());
                    if show_rail && empty {
                        focus_active_rail(&search_key_owner, window, cx);
                        cx.stop_propagation();
                    }
                }
                "right" if plain && !mods.shift => {
                    let snap = build_snapshot(&search_key_owner, cx);
                    if let Some(PickerRow::Model(item)) = snap
                        .highlighted
                        .as_deref()
                        .and_then(|k| snap.rows.iter().find(|r| r.key() == k))
                    {
                        if snap.active_key.as_deref() != Some(item.key.as_str()) {
                            pick_model(
                                &search_key_owner,
                                &item.instance.id,
                                &item.model.id,
                                true,
                                window,
                                cx,
                            );
                        } else {
                            focus_active_effort(&search_key_owner, window, cx);
                        }
                    } else {
                        focus_active_effort(&search_key_owner, window, cx);
                    }
                    cx.stop_propagation();
                }
                _ => {}
            }
        })
        .child(
            svg()
                .path("ph:magnifying-glass")
                .size(px(tokens::ICON_SIZE_XS))
                .flex_none()
                .text_color(theme.muted),
        )
        .child(
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .when(search_empty, |el| {
                    el.child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .overflow_hidden()
                            .text_size(ui::font_px(cx, tokens::TEXT_SIZE_BODY))
                            .text_color(theme.dimmed)
                            .whitespace_nowrap()
                            .child(text(cx, "assistant.searchModels")),
                    )
                })
                .child(search_field),
        );

    let mut list_box = div()
        .id("assistant-picker-list")
        .role(A11y::ListBox)
        .aria_label(SharedString::from(text(cx, "assistant.searchModels")))
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .gap(px(tokens::SPACE_3XS))
        .py(px(tokens::SPACE_LG))
        .pl(px(tokens::SPACE_3XL))
        .pr(px(tokens::SPACE_SM))
        .overflow_y_scroll()
        .track_scroll(&panel.picker_state.list_scroll);

    let mut announcement = None;
    let hide_star_until_hover = snapshot.tab == FAVORITES_TAB && !snapshot.is_searching;
    for (index, row) in snapshot.rows.iter().enumerate() {
        let is_highlighted = snapshot.highlighted.as_deref() == Some(row.key());
        match row {
            PickerRow::Model(item) => {
                let is_active = snapshot.active_key.as_deref() == Some(item.key.as_str());
                let jump = model_jump_label(index);
                let row_key = item.key.clone();
                let hover_owner = owner.clone();
                let pick_owner = owner.clone();
                let pick_inst = item.instance.id.clone();
                let pick_mod = item.model.id.clone();
                let fav_inst = item.instance.id.clone();
                let fav_mod = item.model.id.clone();
                let fav_label = format!(
                    "{}: {}",
                    text(
                        cx,
                        if item.is_favorite {
                            "assistant.removeFavorite"
                        } else {
                            "assistant.addFavorite"
                        }
                    ),
                    item.model.label
                );
                let fav_icon = if item.is_favorite {
                    "ph:star-fill"
                } else {
                    "ph:star"
                };
                let show_star = is_highlighted || (item.is_favorite && !hide_star_until_hover);

                let inst_name = crate::assistant::providers::clear_label(
                    &item.instance,
                    all_instances,
                    &cx.global::<Assistant>().statuses,
                    false,
                );
                let label = format!("{}, {}", item.model.label, inst_name);
                if search_focused && is_highlighted {
                    announcement = Some(label.clone());
                }
                list_box = list_box.child(
                    div()
                        .id(("assistant-picker-row", index))
                        .role(A11y::ListBoxOption)
                        .aria_label(SharedString::from(label))
                        .aria_selected(is_active)
                        .flex_none()
                        .min_h(ui::font_px(cx, tokens::ASSISTANT_PICKER_ROW_HEIGHT))
                        .px(px(tokens::SPACE_3XL))
                        .rounded(px(tokens::RADIUS_XS))
                        .flex()
                        .items_center()
                        .gap(px(tokens::SPACE_3XL))
                        .text_size(ui::font_px(cx, tokens::TEXT_SIZE_BODY))
                        .text_color(theme.text)
                        .when(is_highlighted, |el| el.bg(theme.raised.hover))
                        .control_states(theme.raised, false)
                        .on_mouse_move(move |_: &MouseMoveEvent, _, cx| {
                            if let Some(p) =
                                cx.global_mut::<Assistant>().panels.get_mut(&hover_owner)
                                && p.picker_state.highlighted.as_deref() != Some(row_key.as_str())
                            {
                                p.picker_state.highlighted = Some(row_key.clone());
                                cx.refresh_windows();
                            }
                        })
                        .on_click(move |_: &ClickEvent, window, cx| {
                            pick_model(&pick_owner, &pick_inst, &pick_mod, true, window, cx);
                        })
                        .child(render_provider_icon(
                            item.instance.driver,
                            &item.badge,
                            item.instance.accent_color.as_deref(),
                            14.0,
                            theme,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap(px(tokens::SPACE_3XL))
                                .child(div().min_w_0().truncate().child(item.model.label.clone()))
                                .when(is_active, |el| {
                                    el.child(
                                        svg()
                                            .path("ph:check")
                                            .size(px(tokens::ICON_SIZE_XS))
                                            .flex_none()
                                            .text_color(theme.text),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap(px(tokens::SPACE_LG))
                                .child(
                                    div()
                                        .id(("assistant-picker-star", index))
                                        .debug_selector(move || {
                                            format!("assistant-picker-star-{index}")
                                        })
                                        .role(A11y::Button)
                                        .aria_label(SharedString::from(fav_label.clone()))
                                        .keyboard_control(theme)
                                        .p(px(tokens::SPACE_3XS))
                                        .rounded(px(tokens::RADIUS_XS))
                                        .when(!show_star, |el| el.opacity(0.0))
                                        .focus_visible(move |s| s.opacity(1.0).bg(theme.row.on))
                                        .hover(move |s| s.opacity(1.0).bg(theme.row.hover))
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_click(move |_: &ClickEvent, _, cx| {
                                            cx.stop_propagation();
                                            runtime::toggle_favorite(&fav_inst, &fav_mod, cx);
                                        })
                                        .child(
                                            svg()
                                                .path(fav_icon)
                                                .size(px(tokens::ICON_SIZE_XS))
                                                .text_color(if item.is_favorite {
                                                    warning_color
                                                } else {
                                                    theme.muted
                                                }),
                                        )
                                        .app_tooltip(SharedString::from(fav_label), ""),
                                )
                                .when_some(jump, |el, shortcut| {
                                    el.child(
                                        div()
                                            .px(px(tokens::SPACE_SM))
                                            .py(px(tokens::SPACE_3XS))
                                            .rounded(px(tokens::RADIUS_XS))
                                            .bg(rgba(palette.bg_accented))
                                            .text_color(theme.muted)
                                            .text_size(ui::font_px(cx, tokens::TEXT_SIZE_CAPTION))
                                            .child(shortcut),
                                    )
                                }),
                        ),
                );
            }
            PickerRow::More {
                key,
                instance_id,
                expanded,
            } => {
                let label = text(
                    cx,
                    if *expanded {
                        "assistant.showLess"
                    } else {
                        "assistant.showMore"
                    },
                );
                if search_focused && is_highlighted {
                    announcement = Some(label.clone());
                }
                let toggle_owner = owner.clone();
                let toggle_inst = instance_id.clone();
                let hover_owner = owner.clone();
                let row_key = key.clone();
                list_box = list_box.child(
                    div()
                        .id(("assistant-picker-more", index))
                        .role(A11y::ListBoxOption)
                        .aria_label(SharedString::from(label.clone()))
                        .aria_expanded(*expanded)
                        .flex_none()
                        .min_h(ui::font_px(cx, tokens::ASSISTANT_PICKER_ROW_HEIGHT))
                        .px(px(tokens::SPACE_3XL))
                        .rounded(px(tokens::RADIUS_XS))
                        .flex()
                        .items_center()
                        .text_size(ui::font_px(cx, tokens::TEXT_SIZE_BODY))
                        .text_color(if is_highlighted {
                            theme.text
                        } else {
                            theme.muted
                        })
                        .when(is_highlighted, |el| el.bg(theme.raised.hover))
                        .control_states(theme.raised.lifting(theme.text), false)
                        .on_mouse_move(move |_: &MouseMoveEvent, _, cx| {
                            if let Some(p) =
                                cx.global_mut::<Assistant>().panels.get_mut(&hover_owner)
                                && p.picker_state.highlighted.as_deref() != Some(row_key.as_str())
                            {
                                p.picker_state.highlighted = Some(row_key.clone());
                                cx.refresh_windows();
                            }
                        })
                        .on_click(move |_: &ClickEvent, _, cx| {
                            toggle_legacy(&toggle_owner, &toggle_inst, cx);
                        })
                        .child(label),
                );
            }
        }
    }

    // Empty / Loading / Error states inside the list column
    if snapshot.rows.is_empty() {
        let active_tab_inst = snapshot
            .instances
            .iter()
            .find(|i| i.id == snapshot.tab)
            .or(snapshot.selected_instance.as_ref());
        let catalog_state = active_tab_inst
            .and_then(|inst| cx.global::<Assistant>().catalogs.get(&inst.id))
            .cloned();
        match catalog_state {
            Some(Catalog::Checking)
                if !snapshot.is_searching
                    && snapshot.tab != FAVORITES_TAB
                    && runtime::checking_indicator_shown(cx) =>
            {
                list_box = list_box.child(
                    div()
                        .id("assistant-picker-checking")
                        .role(A11y::Status)
                        .flex()
                        .items_center()
                        .gap(px(tokens::SPACE_LG))
                        .p(px(tokens::SPACE_3XL))
                        .text_size(ui::font_px(cx, tokens::TEXT_SIZE_BODY_SM))
                        .text_color(theme.muted)
                        .child(crate::ui::motion::icon(
                            "ph:circle-notch",
                            px(tokens::ICON_SIZE_XS),
                            theme.muted,
                        ))
                        .child(text(cx, "assistant.statusChecking")),
                );
            }
            Some(catalog @ (Catalog::Blocked(_) | Catalog::Failed(_)))
                if !snapshot.is_searching && snapshot.tab != FAVORITES_TAB =>
            {
                let retry_inst = active_tab_inst.cloned();
                let why = retry_inst
                    .as_ref()
                    .and_then(|inst| catalog.reason(inst, &cx.global::<Settings>().active.strings))
                    .unwrap_or_default();
                let retry_label = text(cx, "assistant.turnRetry");
                list_box = list_box.child(
                    div()
                        .id("assistant-picker-error")
                        .role(A11y::Alert)
                        .flex()
                        .flex_col()
                        .gap(px(tokens::SPACE_LG))
                        .m(px(tokens::SPACE_3XL))
                        .p(px(tokens::SPACE_3XL))
                        .rounded(px(tokens::RADIUS_MD))
                        .border_1()
                        .border_color(theme.error.opacity(0.28))
                        .bg(theme.error.opacity(0.08))
                        .text_size(ui::font_px(cx, tokens::TEXT_SIZE_BODY_SM))
                        .child(
                            div()
                                .flex()
                                .items_start()
                                .gap(px(tokens::SPACE_LG))
                                .child(
                                    svg()
                                        .path("ph:warning-circle")
                                        .size(px(tokens::ICON_SIZE_XS))
                                        .flex_none()
                                        .mt(px(2.0))
                                        .text_color(theme.error),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .whitespace_normal()
                                        .text_color(theme.text)
                                        .child(format!(
                                            "{} · {why}",
                                            text(cx, "assistant.statusUnavailable")
                                        )),
                                ),
                        )
                        .when_some(retry_inst, |el, inst| {
                            let retry_key_inst = inst.clone();
                            el.child(
                                div().flex().child(
                                    div()
                                        .id("assistant-picker-retry")
                                        .role(A11y::Button)
                                        .aria_label(SharedString::from(retry_label.clone()))
                                        .keyboard_control(theme)
                                        .flex()
                                        .items_center()
                                        .gap(px(tokens::SPACE_SM))
                                        .px(px(tokens::SPACE_3XL))
                                        .py(px(tokens::SPACE_SM))
                                        .rounded(px(tokens::RADIUS_SM))
                                        .border_1()
                                        .border_color(theme.border)
                                        .bg(theme.chrome)
                                        .text_size(ui::font_px(cx, tokens::TEXT_SIZE_KICKER))
                                        .text_color(theme.text)
                                        .control_states(theme.raised, false)
                                        .on_click(move |_: &ClickEvent, _, cx| {
                                            runtime::probe(&inst, cx);
                                        })
                                        .on_key_down(move |event: &KeyDownEvent, _, cx| {
                                            if matches!(
                                                event.keystroke.key.as_str(),
                                                "enter" | "space"
                                            ) && !event.keystroke.modifiers.modified()
                                            {
                                                runtime::probe(&retry_key_inst, cx);
                                                cx.stop_propagation();
                                            }
                                        })
                                        .child(
                                            svg()
                                                .path("ph:arrows-clockwise")
                                                .size(px(tokens::ICON_SIZE_XS))
                                                .text_color(theme.muted),
                                        )
                                        .child(retry_label),
                                ),
                            )
                        }),
                );
            }
            _ => {
                let empty_key = if snapshot.tab == FAVORITES_TAB && !snapshot.is_searching {
                    "assistant.noFavorites"
                } else {
                    "assistant.noModelsFound"
                };
                list_box = list_box.child(
                    div()
                        .id("assistant-picker-empty")
                        .p(px(tokens::SPACE_3XL))
                        .text_size(ui::font_px(cx, tokens::TEXT_SIZE_BODY_SM))
                        .text_color(theme.muted)
                        .child(text(cx, empty_key)),
                );
            }
        }
    }

    let list_col = div()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .flex()
        .flex_col()
        .bg(bg_column)
        .when(show_rail, |el| el.border_l_1().border_color(theme.border))
        // Options are siblings of the focused input, outside GPUI's active-descendant scope.
        .child(search_row.when_some(announcement, |row, label| {
            row.child(
                div()
                    .id("assistant-picker-highlight")
                    .absolute()
                    .inset_0()
                    .message(Voice::Status, label),
            )
        }))
        .child(list_box);

    let list_and_rail = div()
        .debug_selector(|| "assistant-picker-list-and-rail".to_owned())
        .flex()
        .flex_row()
        .min_w_0()
        .min_h_0()
        .overflow_hidden()
        .when(!stacked, |el| el.flex_1().h_full())
        .when(stacked, |el| {
            // Both halves give way to a short window in proportion to these heights.
            el.w_full()
                .h(px(tokens::ASSISTANT_PICKER_STACKED_LIST_HEIGHT))
                .flex_shrink(1.)
        })
        .when_some(rail_el, |el, rail| el.child(rail))
        .child(list_col);

    // ── Right Reasoning Effort Column ────────────────────────────────────
    let effort_model_label = snapshot
        .selected_model
        .as_ref()
        .map(|m| m.label.clone())
        .unwrap_or_default();
    let efforts = snapshot
        .selected_model
        .as_ref()
        .and_then(|m| m.efforts.clone())
        .unwrap_or_default();
    let effort_ids: Vec<String> = efforts.iter().map(|e| e.id.clone()).collect();

    let effort_header = div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(tokens::SPACE_3XL))
        .mx(px(tokens::SPACE_9XL))
        .mt(px(tokens::SPACE_6XL))
        .pb(px(tokens::SPACE_LG))
        .border_b_1()
        .border_color(theme.border)
        .text_color(theme.muted)
        .child(
            div()
                .flex_none()
                .text_size(ui::font_px(cx, tokens::TEXT_SIZE_BODY))
                .child(text(cx, "assistant.reasoning")),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_right()
                .truncate()
                .text_size(ui::font_px(cx, tokens::TEXT_SIZE_CAPTION))
                .child(effort_model_label),
        );

    let effort_body = if efforts.is_empty() {
        div()
            .id("assistant-picker-effort-empty")
            .px(px(tokens::SPACE_9XL))
            .py(px(tokens::SPACE_3XL))
            .text_size(ui::font_px(cx, tokens::TEXT_SIZE_BODY))
            .text_color(theme.muted)
            .child(text(cx, "assistant.noEffortLevels"))
            .into_any_element()
    } else {
        let mut rows_div = div()
            .id("assistant-picker-efforts")
            .role(A11y::RadioGroup)
            .aria_label(SharedString::from(text(cx, "assistant.reasoning")))
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(tokens::SPACE_3XS))
            .px(px(tokens::SPACE_3XL))
            .py(px(tokens::SPACE_LG))
            .overflow_y_scroll()
            .track_scroll(&panel.picker_state.effort_scroll);

        for (idx, level) in efforts.iter().enumerate() {
            let is_selected = level.id == snapshot.selected_effort;
            let level_id = level.id.clone();
            let click_owner = owner.clone();
            let key_owner = owner.clone();
            let key_level_id = level.id.clone();
            let fh = panel.picker_state.effort_focus.get(idx).cloned();
            let default_text = text(cx, "assistant.effortDefault");
            let name = effort_name(level, cx);

            rows_div = rows_div.child(
                div()
                    .id(("assistant-picker-effort", idx))
                    .role(A11y::RadioButton)
                    .aria_label(SharedString::from(name.clone()))
                    .aria_toggled(if is_selected {
                        Toggled::True
                    } else {
                        Toggled::False
                    })
                    .when_some(fh, |el, h| el.track_focus(&h))
                    .keyboard_control(theme)
                    .flex_none()
                    .min_h(ui::font_px(cx, tokens::ASSISTANT_PICKER_ROW_HEIGHT))
                    .px(px(tokens::SPACE_3XL))
                    .rounded(px(tokens::RADIUS_XS))
                    .flex()
                    .items_center()
                    .gap(px(tokens::SPACE_3XL))
                    .text_size(ui::font_px(cx, tokens::TEXT_SIZE_BODY))
                    .text_color(theme.text)
                    .control_states(theme.raised, false)
                    .on_click(move |_: &ClickEvent, _, cx| {
                        let id = level_id.clone();
                        choose(&click_owner, cx, |c| c.effort = Some(id));
                    })
                    .on_key_down(move |event: &KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space")
                            && !event.keystroke.modifiers.modified()
                        {
                            let id = key_level_id.clone();
                            choose(&key_owner, cx, |c| c.effort = Some(id));
                            cx.stop_propagation();
                        }
                    })
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .when(is_selected, |el| {
                        el.child(
                            svg()
                                .path("ph:check")
                                .size(px(tokens::ICON_SIZE_XS))
                                .flex_none()
                                .text_color(theme.text),
                        )
                    })
                    .when(!is_selected && level.is_default, |el| {
                        el.child(
                            div()
                                .flex_none()
                                .text_size(ui::font_px(cx, tokens::TEXT_SIZE_CAPTION))
                                .text_color(theme.dimmed)
                                .child(default_text),
                        )
                    }),
            );
        }
        rows_div.into_any_element()
    };

    let effort_nav_owner = owner.clone();
    let effort_col = div()
        .id("assistant-picker-effort-column")
        .debug_selector(|| "assistant-picker-effort-column".to_owned())
        .flex()
        .flex_col()
        .min_h_0()
        .bg(bg_column)
        .when(!stacked, |el| {
            el.flex_none()
                .w(px(EFFORT_WIDTH))
                .h_full()
                .border_l_1()
                .border_color(theme.border)
        })
        .when(stacked, |el| {
            el.w_full()
                .h(px(tokens::ASSISTANT_PICKER_STACKED_EFFORT_HEIGHT))
                .flex_shrink(1.)
                .border_t_1()
                .border_color(theme.border)
        })
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            if event.keystroke.modifiers.modified() {
                return;
            }
            match event.keystroke.key.as_str() {
                "left" => {
                    focus_search(&effort_nav_owner, window, cx);
                    cx.stop_propagation();
                }
                "down" | "up" if !effort_ids.is_empty() => {
                    let current = cx
                        .global::<Assistant>()
                        .panels
                        .get(&effort_nav_owner)
                        .and_then(|p| {
                            p.picker_state
                                .effort_focus
                                .iter()
                                .position(|fh| fh.is_focused(window))
                        })
                        .unwrap_or(0);
                    let next = if event.keystroke.key.as_str() == "down" {
                        (current + 1).min(effort_ids.len() - 1)
                    } else {
                        current.saturating_sub(1)
                    };
                    if let Some(next_id) = effort_ids.get(next).cloned() {
                        choose(&effort_nav_owner, cx, |c| c.effort = Some(next_id));
                    }
                    if let Some(fh) = cx
                        .global::<Assistant>()
                        .panels
                        .get(&effort_nav_owner)
                        .and_then(|p| p.picker_state.effort_focus.get(next).cloned())
                    {
                        window.focus(&fh, cx);
                    }
                    cx.stop_propagation();
                }
                _ => {}
            }
        })
        .child(effort_header)
        .child(effort_body);

    // ── Reserved Speed Footer (fixed height even when Fast is unavailable) ─
    let speed_handles = panel.picker_state.speed_focus.clone();
    let footer = div()
        .id("assistant-picker-footer")
        .flex_none()
        .h(ui::font_px(cx, FOOTER_HEIGHT))
        .flex()
        .items_center()
        .gap(px(tokens::SPACE_3XL))
        .px(px(tokens::SPACE_9XL))
        .border_t_1()
        .border_color(theme.border)
        .bg(bg_column)
        .when(snapshot.supports_fast, |el| {
            let std_owner = owner.clone();
            let fast_owner = owner.clone();
            let speed_key_owner = owner.clone();
            let std_focus = speed_handles[0].clone();
            let fast_focus = speed_handles[1].clone();
            let nav_handles = speed_handles.clone();
            let is_fast = snapshot.selected_fast;
            el.child(
                div()
                    .id("assistant-picker-speed")
                    .role(A11y::RadioGroup)
                    .aria_label(SharedString::from(text(cx, "assistant.speedMode")))
                    .flex()
                    .items_center()
                    .p(px(tokens::SPACE_3XS))
                    .rounded(px(tokens::RADIUS_2XL))
                    .bg(bg_speed_track)
                    .on_key_down(move |event: &KeyDownEvent, window, cx| {
                        if event.keystroke.modifiers.modified() {
                            return;
                        }
                        if matches!(
                            event.keystroke.key.as_str(),
                            "left" | "right" | "up" | "down"
                        ) {
                            let next_fast = !is_fast;
                            choose(&speed_key_owner, cx, |c| c.fast = next_fast);
                            window.focus(&nav_handles[usize::from(next_fast)], cx);
                            cx.stop_propagation();
                        }
                    })
                    .child(
                        div()
                            .id("assistant-speed-standard")
                            .role(A11y::RadioButton)
                            .aria_label(SharedString::from(text(cx, "assistant.speedStandard")))
                            .aria_toggled(if !is_fast {
                                Toggled::True
                            } else {
                                Toggled::False
                            })
                            .track_focus(&std_focus)
                            .keyboard_control(theme)
                            .h(ui::font_px(cx, tokens::CONTROL_HEIGHT_XS))
                            .px(px(tokens::SPACE_3XL))
                            .rounded_l(px(tokens::RADIUS_MD))
                            .flex()
                            .items_center()
                            .text_size(ui::font_px(cx, tokens::TEXT_SIZE_CAPTION))
                            .text_color(theme.muted)
                            .control_states(theme.raised.lifting(theme.text), !is_fast)
                            .on_click(move |_: &ClickEvent, _, cx| {
                                choose(&std_owner, cx, |c| c.fast = false);
                            })
                            .child(text(cx, "assistant.speedStandard")),
                    )
                    .child(
                        div()
                            .id("assistant-speed-fast")
                            .role(A11y::RadioButton)
                            .aria_label(SharedString::from(text(cx, "assistant.speedFast")))
                            .aria_toggled(if is_fast {
                                Toggled::True
                            } else {
                                Toggled::False
                            })
                            .track_focus(&fast_focus)
                            .keyboard_control(theme)
                            .h(ui::font_px(cx, tokens::CONTROL_HEIGHT_XS))
                            .px(px(tokens::SPACE_3XL))
                            .rounded_r(px(tokens::RADIUS_MD))
                            .flex()
                            .items_center()
                            .gap(px(tokens::SPACE_SM))
                            .text_size(ui::font_px(cx, tokens::TEXT_SIZE_CAPTION))
                            .text_color(theme.muted)
                            .control_states(theme.raised.lifting(theme.text), is_fast)
                            .on_click(move |_: &ClickEvent, _, cx| {
                                choose(&fast_owner, cx, |c| c.fast = true);
                            })
                            .child(
                                svg()
                                    .path("ph:lightning-fill")
                                    .size(px(tokens::SPACE_9XL))
                                    .flex_none()
                                    .text_color(if is_fast { theme.primary } else { theme.muted }),
                            )
                            .child(text(cx, "assistant.speedFast")),
                    ),
            )
        });

    let jump_owner = owner.clone();
    div()
        .id("assistant-model-picker")
        .when(!stacked, |el| el.w(px(wide_width)))
        .when(stacked, |el| el.max_w(px(max_width)))
        .h(px(total_height))
        .flex()
        .flex_col()
        .overflow_hidden()
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            if let Some(index) = model_jump_index(&event.keystroke) {
                let snap = build_snapshot(&jump_owner, cx);
                if let Some(PickerRow::Model(item)) = snap.rows.get(index) {
                    pick_model(
                        &jump_owner,
                        &item.instance.id,
                        &item.model.id,
                        true,
                        window,
                        cx,
                    );
                }
                cx.stop_propagation();
            }
        })
        .child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .when(!stacked, |el| el.flex_row())
                .when(stacked, |el| el.flex_col())
                .child(list_and_rail)
                .child(effort_col),
        )
        .child(footer)
        .into_any_element()
}
