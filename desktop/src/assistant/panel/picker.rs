//! Model, effort, speed, and favorites picker inside the assistant panel.
use super::{focus_composer, secret_control, selected_instance, text};
use crate::{
    assistant::{
        chat::DocumentTab,
        models,
        runtime::{self, Assistant, Catalog},
    },
    shell::theme::{KeyboardControl, Theme},
};
use gpui::{
    AnyElement, App, ClickEvent, KeyDownEvent, Role as A11y, SharedString, Window, div, prelude::*,
};

pub(super) fn toggle_picker(owner: &DocumentTab, cx: &mut App) {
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

pub(super) fn choose(owner: &DocumentTab, cx: &mut App, change: impl FnOnce(&mut models::Choice)) {
    let Some(instance) = runtime::selected_for(owner, cx) else {
        return;
    };
    runtime::update_choice(owner, &instance, cx, change);
}

/// The model, its efforts and its speed: only what the provider reports.
pub(super) fn picker(owner: &DocumentTab, theme: Theme, cx: &App) -> AnyElement {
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
        .aria_toggled(if selected {
            gpui::Toggled::True
        } else {
            gpui::Toggled::False
        })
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
pub(super) fn model_summary(owner: &DocumentTab, cx: &App) -> String {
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
