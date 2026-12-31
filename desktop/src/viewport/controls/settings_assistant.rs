//! Assistant panel, provider manager, and External MCP sections of the Settings page,
//! matching Stable's `SettingsAgentPanel.vue` and `SettingsAgentInstanceCard.vue`.
//!
//! The provider manager's state and its changes are in `settings_providers.rs`.
use super::{
    can_edit_settings, matches_query,
    settings_providers::{
        AddForm, AssistantSettingsState, Detail, Kind, Modal, Setting, Split, args_configured,
        instances,
    },
};
use crate::shell::status::{Message as _, Voice};
use crate::ui::ControlStates as _;
use crate::ui::swatch;
use crate::{
    assistant::{
        self,
        codex_registration::{self, State as Registration},
        models::Model,
        panel::provider_icon,
        providers::{Blocked, Driver, Instance, account::Auth},
        runtime::{self, Assistant, Catalog},
        secrets::Secret,
    },
    field::{self, Field},
    shell::{
        catalog::Strings,
        settings::{PreferenceEdit, Settings},
        theme::{KeyboardControl, Theme},
    },
    ui::{self, Heading as _, IconButton, Switch, SwitchSize, mono_font, tokens},
};
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, FontWeight, Hsla, KeyDownEvent, MouseButton,
    Role, SharedString, Toggled, Window, canvas, div, prelude::*, px, relative, rgba, svg,
};
use std::{rc::Rc, time::Instant};

/// Minimum main-column logical width for the side-by-side provider rail and detail pane.
pub(super) const PROVIDER_SPLIT_MIN_WIDTH: f32 = 640.0;

/// Minimum detail-pane width for side-by-side label/value rows inside the provider detail view.
const DETAIL_TWO_COL_MIN_WIDTH: f32 = 480.0;

/// Responsive breakpoint for the Assistant provider split view: side-by-side on wide windows
/// (`>= 640px` scaled) and stacked vertically on narrow windows (`< 640px` scaled).
pub(super) fn assistant_split_layout(main_width: f32, scale: f32) -> bool {
    main_width >= PROVIDER_SPLIT_MIN_WIDTH * scale
}

/// Layout and visual parameters forwarded from `settings_page.rs`.
#[derive(Clone, Copy)]
pub(super) struct AssistantSectionLayout {
    pub(super) theme: Theme,
    pub(super) scale: f32,
    pub(super) editable: bool,
    pub(super) main_width: f32,
    pub(super) two_col: bool,
    pub(super) display_font: &'static str,
}

/// Loads configured provider instances and External MCP status once when Settings opens.
pub(super) fn prepare_on_open(cx: &mut App) {
    if !cx.has_global::<Assistant>() {
        return;
    }
    runtime::load_instances(cx);
    runtime::refresh_guide(cx);
    // Stable reads each provider's state when Settings opens.
    if cx.global::<Settings>().active.assistant {
        runtime::probe_enabled(cx);
    }
    let first = cx
        .global::<Assistant>()
        .instances
        .as_ref()
        .and_then(|list| list.first())
        .map(|inst| inst.id.clone());
    if let Some(id) = first {
        runtime::refresh_secrets(&id, cx);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProviderTone {
    Ready,
    Checking,
    Warning,
    Error,
    Disabled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ProviderStatus {
    pub(super) tone: ProviderTone,
    pub(super) headline: String,
    pub(super) message: Option<String>,
}

/// One model row rendered inside the Settings provider detail Models section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SettingsModelItem {
    pub(super) id: String,
    pub(super) label: String,
    pub(super) is_custom: bool,
    pub(super) is_hidden: bool,
    pub(super) is_favorite: bool,
}

pub(super) fn provider_status(
    instance: &Instance,
    assistant: Option<&Assistant>,
    strings: &Strings,
) -> ProviderStatus {
    let catalog = assistant.and_then(|a| a.catalogs.get(&instance.id));
    let secrets = assistant.and_then(|a| a.secrets.get(&instance.id));
    let arguments = assistant.and_then(|a| a.launch_args.get(&instance.id));
    let checked = assistant.and_then(|a| a.statuses.get(&instance.id));
    let display_name = instance.label();
    if !instance.enabled {
        return ProviderStatus {
            tone: ProviderTone::Disabled,
            headline: strings.text("assistant.stateDisabled").to_owned(),
            message: None,
        };
    }
    if matches!(catalog, Some(Catalog::Checking)) {
        return ProviderStatus {
            tone: ProviderTone::Checking,
            headline: strings.text("assistant.statusChecking").to_owned(),
            message: None,
        };
    }
    if instance.launch_args_secret
        && matches!(
            arguments,
            Some(Secret::NotConfigured | Secret::NeedsReauthorization | Secret::Revoked)
        )
    {
        return ProviderStatus {
            tone: ProviderTone::Warning,
            headline: strings.text("assistant.statusNeedsAttention").to_owned(),
            message: Some(
                strings
                    .text("dialogs.agentAssistant.argsUnreadable")
                    .replace("{label}", &display_name),
            ),
        };
    }
    if let Some(entries) = secrets {
        for (_, secret) in entries {
            if let Secret::Unavailable(failure) = secret {
                return ProviderStatus {
                    tone: ProviderTone::Error,
                    headline: strings.text("assistant.statusUnavailable").to_owned(),
                    message: Some(format!(
                        "{} ({failure})",
                        strings.text("dialogs.agentAssistant.secureStorageUnavailable")
                    )),
                };
            }
        }
        for (name, secret) in entries {
            if matches!(secret, Secret::NeedsReauthorization | Secret::Revoked) {
                return ProviderStatus {
                    tone: ProviderTone::Warning,
                    headline: strings.text("assistant.statusNeedsAttention").to_owned(),
                    message: Some(
                        strings
                            .text("dialogs.agentAssistant.secretUnreadable")
                            .replace("{label}", &display_name)
                            .replace("{name}", name),
                    ),
                };
            }
        }
    }
    if let Some(checked) = checked.filter(|c| c.auth == Auth::SignedOut) {
        return ProviderStatus {
            tone: ProviderTone::Warning,
            headline: strings.text("assistant.statusNotAuthenticated").to_owned(),
            message: Some(checked.sign_in_message(instance, strings)),
        };
    }
    if let Some(catalog @ (Catalog::Blocked(_) | Catalog::Failed(_))) = catalog {
        if matches!(catalog, Catalog::Blocked(Blocked::Disabled)) {
            return ProviderStatus {
                tone: ProviderTone::Disabled,
                headline: strings.text("assistant.stateDisabled").to_owned(),
                message: None,
            };
        }
        let headline = if catalog.is_missing() {
            "assistant.statusNotFound"
        } else {
            "assistant.statusUnavailable"
        };
        return ProviderStatus {
            tone: ProviderTone::Error,
            headline: strings.text(headline).to_owned(),
            message: catalog.reason(instance, strings),
        };
    }
    let method = match checked.map(|c| &c.auth) {
        Some(Auth::SignedIn(method)) => Some(method.as_deref()),
        Some(Auth::Endpoint) => Some(Some(strings.text("assistant.authCustomEndpoint"))),
        Some(Auth::Unknown | Auth::SignedOut) | None => None,
    };
    let unchecked = method.is_none() && !assistant.is_some_and(|a| a.is_checked(instance));
    ProviderStatus {
        tone: if unchecked {
            ProviderTone::Disabled
        } else {
            ProviderTone::Ready
        },
        headline: match method {
            Some(Some(method)) => strings
                .text("assistant.statusAuthenticatedWith")
                .replace("{method}", method),
            Some(None) => strings.text("assistant.statusAuthenticated").to_owned(),
            None if unchecked => strings.text("assistant.statusUnchecked").to_owned(),
            None => strings.text("assistant.statusAvailable").to_owned(),
        },
        message: None,
    }
}

/// The version beside a provider's name (`formatSettingsAssistantVersion`).
fn version_label(
    instance: &Instance,
    layout: AssistantSectionLayout,
    cx: &App,
) -> Option<gpui::Div> {
    let status = cx.try_global::<Assistant>()?.statuses.get(&instance.id)?;
    let version = status.version.as_ref()?;
    Some(
        div()
            .flex_none()
            .font_family(mono_font(cx))
            .text_size(px(tokens::TEXT_SIZE_CAPTION * layout.scale))
            .text_color(layout.theme.dimmed)
            .child(format!("v{version}")),
    )
}

/// The header's refresh button says when a provider was last checked.
fn refresh_label(checking: bool, checked: Option<Instant>, strings: &Strings) -> String {
    let Some(minutes) = checked
        .map(|at| at.elapsed().as_secs() / 60)
        .filter(|_| !checking)
    else {
        let key = if checking {
            "assistant.refreshingProviders"
        } else {
            "assistant.refreshProviders"
        };
        return strings.text(key).to_owned();
    };
    let (key, count) = match minutes {
        0 => return strings.text("assistant.checkedJustNow").to_owned(),
        1..60 => ("assistant.checkedMinutesAgo", minutes),
        _ => ("assistant.checkedHoursAgo", minutes / 60),
    };
    strings.text(key).replace("{count}", &count.to_string())
}

/// Merges reported, custom, and hidden models for Settings display (unlike the panel picker,
/// hidden reported models stay visible here with a hidden tag).
pub(super) fn settings_models(
    instance: &Instance,
    reported: &[Model],
    favorites: &[String],
) -> Vec<SettingsModelItem> {
    let mut items: Vec<SettingsModelItem> = reported
        .iter()
        .map(|model| {
            let custom_override = instance
                .custom_models
                .iter()
                .find(|(slug, _)| slug == &model.id);
            let is_custom = model.is_custom || custom_override.is_some();
            let label = custom_override
                .and_then(|(_, name)| name.as_deref())
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map_or_else(|| model.label.clone(), str::to_owned);
            let is_hidden = !is_custom && instance.hidden_models.contains(&model.id);
            let is_favorite = favorites.iter().any(|fav| fav == &model.id);
            SettingsModelItem {
                id: model.id.clone(),
                label,
                is_custom,
                is_hidden,
                is_favorite,
            }
        })
        .collect();

    for (slug, name) in &instance.custom_models {
        if !items.iter().any(|item| &item.id == slug) {
            let label = name
                .as_deref()
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .unwrap_or(slug)
                .to_owned();
            let is_favorite = favorites.iter().any(|fav| fav == slug);
            items.push(SettingsModelItem {
                id: slug.clone(),
                label,
                is_custom: true,
                is_hidden: false,
                is_favorite,
            });
        }
    }

    items
}

pub(super) fn filter_models(items: &[SettingsModelItem], query: &str) -> Vec<SettingsModelItem> {
    let trimmed = query.trim().to_lowercase();
    if trimmed.is_empty() {
        return items.to_vec();
    }
    items
        .iter()
        .filter(|item| {
            item.label.to_lowercase().contains(&trimmed)
                || item.id.to_lowercase().contains(&trimmed)
        })
        .cloned()
        .collect()
}

fn tone_dot_color(tone: ProviderTone, theme: Theme, dark: bool) -> Hsla {
    let palette = crate::ui::contrast::palette(dark);
    match tone {
        ProviderTone::Ready => theme.success,
        ProviderTone::Warning => rgba(palette.warning_ink).into(),
        ProviderTone::Error => theme.error,
        ProviderTone::Checking | ProviderTone::Disabled => theme.muted,
    }
}

fn refresh_single_provider(instance: Instance, cx: &mut App) {
    if !cx.has_global::<Assistant>() {
        return;
    }
    runtime::load_instances(cx);
    runtime::refresh_secrets(&instance.id, cx);
    if instance.enabled {
        runtime::probe(&instance, true, cx);
    }
    cx.refresh_windows();
}

fn refresh_all_providers(selected_id: Option<String>, cx: &mut App) {
    if !cx.has_global::<Assistant>() {
        return;
    }
    runtime::load_instances(cx);
    let instances = cx
        .global::<Assistant>()
        .instances
        .clone()
        .unwrap_or_default();
    if let Some(id) = selected_id.or_else(|| instances.first().map(|inst| inst.id.clone())) {
        runtime::refresh_secrets(&id, cx);
    }
    for instance in instances {
        if !instance.enabled {
            continue;
        }
        runtime::probe(&instance, true, cx);
    }
    cx.refresh_windows();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum McpStatusKind {
    Configured,
    Disabled,
    Missing,
    Mismatched,
    Error,
    Starting,
    CodexMissing,
}

struct McpPresentation {
    icon: &'static str,
    icon_color: Hsla,
    label: String,
    hint: String,
    needs_repair: bool,
    codex_missing: bool,
    busy: bool,
    server_name: String,
    server_url: String,
    codex_location: String,
}

fn mcp_presentation(enabled: bool, theme: Theme, dark: bool, cx: &App) -> McpPresentation {
    let strings = &cx.global::<Settings>().active.strings;
    let palette = crate::ui::contrast::palette(dark);
    let warning_color: Hsla = rgba(palette.warning_ink).into();
    let assistant = cx.try_global::<Assistant>();
    let running = assistant.is_some_and(|a| a.external.is_some());
    let guide = assistant.map(|a| &a.guide);
    let busy = guide.is_some_and(|g| g.busy);
    let error = guide.and_then(|g| g.error.clone());
    let codex = guide.and_then(|g| g.codex.clone());
    let registration = guide.and_then(|g| g.registration.clone());
    let codex_installed = codex.is_some();

    let kind = if !enabled && guide.is_some_and(|g| g.off) {
        McpStatusKind::Disabled
    } else if busy {
        McpStatusKind::Starting
    } else if error.is_some() {
        McpStatusKind::Error
    } else if !enabled {
        McpStatusKind::Disabled
    } else if !codex_installed {
        McpStatusKind::CodexMissing
    } else if running && registration == Some(Registration::Configured) {
        McpStatusKind::Configured
    } else {
        match registration {
            Some(Registration::Configured) => McpStatusKind::Configured,
            Some(Registration::Mismatched) => McpStatusKind::Mismatched,
            Some(Registration::Missing) => McpStatusKind::Missing,
            None => McpStatusKind::Starting,
        }
    };

    let needs_repair = enabled
        && !busy
        && codex_installed
        && (!running || registration != Some(Registration::Configured));

    let label = match kind {
        McpStatusKind::Configured => strings.text("settings.agentMcpStatusReady"),
        McpStatusKind::Disabled => strings.text("settings.agentMcpStatusDisabled"),
        McpStatusKind::Missing => strings.text("settings.agentMcpStatusMissing"),
        McpStatusKind::Mismatched => strings.text("settings.agentMcpStatusMismatched"),
        McpStatusKind::Error => strings.text("settings.agentMcpStatusError"),
        McpStatusKind::Starting => strings.text("settings.agentMcpStatusStarting"),
        McpStatusKind::CodexMissing => strings.text("settings.agentMcpStatusCodexMissing"),
    }
    .to_owned();

    let hint = if let Some(err) = error {
        err
    } else if !enabled {
        strings.text("settings.agentMcpDescription").to_owned()
    } else if !codex_installed && !busy {
        strings.text("settings.agentMcpInstallHint").to_owned()
    } else if !running {
        strings
            .text("settings.agentMcpStatusServerStopped")
            .to_owned()
    } else if registration != Some(Registration::Configured) {
        strings
            .text("settings.agentMcpStatusMismatchedHint")
            .to_owned()
    } else {
        strings.text("settings.agentMcpStatusReadyHint").to_owned()
    };

    let (icon, icon_color) = match kind {
        McpStatusKind::Configured => ("ph:check-circle", theme.success),
        McpStatusKind::Starting => (
            if assistant.is_some_and(|a| a.checking_delay.is_shown()) {
                "ph:circle-notch"
            } else {
                "ph:dots-three"
            },
            theme.dimmed,
        ),
        McpStatusKind::Disabled => ("ph:chat-circle-dots", theme.dimmed),
        McpStatusKind::Error => ("ph:warning-circle", theme.error),
        McpStatusKind::Missing | McpStatusKind::Mismatched | McpStatusKind::CodexMissing => {
            ("ph:warning-circle", warning_color)
        }
    };

    let unavailable = strings.text("settings.agentMcpUnavailable");
    let server_name = guide
        .map(|g| g.server.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(unavailable)
        .to_owned();
    let server_url = guide
        .map(|g| g.url.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(unavailable)
        .to_owned();
    let codex_location = match codex {
        Some(path) => path.to_string_lossy().into_owned(),
        None => strings.text("settings.agentMcpCodexMissing").to_owned(),
    };

    McpPresentation {
        icon,
        icon_color,
        label,
        hint,
        needs_repair,
        codex_missing: !codex_installed && !busy,
        busy,
        server_name,
        server_url,
        codex_location,
    }
}

fn matches_assistant_query(query: &str, cx: &App) -> bool {
    if query.trim().is_empty() {
        return true;
    }
    let strings = &cx.global::<Settings>().active.strings;
    let mut haystacks: Vec<String> = [
        "settings.assistantPanel",
        "settings.assistantPanelDescription",
        "settings.assistantPanelToggle",
        "settings.assistantPanelStatusEnabled",
        "settings.assistantPanelStatusDisabled",
        "assistant.providers",
        "assistant.addProvider",
        "assistant.refreshProviders",
        "assistant.displayName",
        "assistant.accentColor",
        "assistant.runtime",
        "assistant.binaryPath",
        "assistant.launchArgs",
        "assistant.environment",
        "assistant.environmentVariables",
        "assistant.modelsSection",
    ]
    .into_iter()
    .map(|key| strings.text(key).to_owned())
    .collect();
    if let Some(instances) = cx
        .try_global::<Assistant>()
        .and_then(|a| a.instances.as_ref())
    {
        for instance in instances {
            haystacks.push(instance.label());
            haystacks.push(instance.driver.label().to_owned());
        }
    }
    let refs: Vec<&str> = haystacks.iter().map(String::as_str).collect();
    matches_query(query, &refs)
}

fn matches_mcp_query(query: &str, cx: &App) -> bool {
    if query.trim().is_empty() {
        return true;
    }
    let strings = &cx.global::<Settings>().active.strings;
    let haystacks: Vec<&str> = [
        "settings.agentMcp",
        "settings.agentMcpDescription",
        "settings.agentMcpSetupGuide",
        "settings.agentMcpEnable",
        "settings.agentMcpDisable",
        "settings.agentMcpRepair",
        "settings.agentMcpRefresh",
        "settings.agentMcpInstallCodex",
        "settings.agentMcpInstallHint",
        "settings.agentMcpServerName",
        "settings.agentMcpUrl",
        "settings.agentMcpCodex",
    ]
    .into_iter()
    .map(|key| strings.text(key))
    .collect();
    matches_query(query, &haystacks)
}

struct ActionButtonSpec {
    debug_name: String,
    icon: &'static str,
    label: String,
    primary: bool,
    disabled: bool,
    dark: bool,
}

/// Renders a fixed-border button with leading icon and label that keeps constant geometry
/// across hover, focus, and press.
fn action_button(
    id: impl Into<gpui::ElementId>,
    spec: ActionButtonSpec,
    layout: AssistantSectionLayout,
    on_activate: impl Fn(&mut Window, &mut App) + Clone + 'static,
) -> gpui::Stateful<gpui::Div> {
    let theme = layout.theme;
    let scale = layout.scale;
    let palette = crate::ui::contrast::palette(spec.dark);
    let primary_fg: Hsla = rgba(palette.primary_fg).into();
    let primary_hover: Hsla = rgba(palette.primary_hover).into();
    let primary = spec.primary;
    let fg = if primary { primary_fg } else { theme.text };
    let border = if primary { theme.primary } else { theme.border };
    let debug_name = spec.debug_name;

    let mut btn = div()
        .id(id)
        .debug_selector(move || debug_name.clone())
        .role(Role::Button)
        .aria_label(SharedString::from(spec.label.clone()))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(px(tokens::SPACE_SM * scale))
        .h(px(tokens::CONTROL_HEIGHT_SM * scale))
        .px(px(tokens::SPACE_9XL * scale))
        .rounded(px(tokens::CONTROL_RADIUS))
        .border_1()
        .border_color(border)
        .when(primary, |d| d.bg(theme.primary))
        .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .child(
            svg()
                .path(spec.icon)
                .size(px(tokens::ICON_SIZE_XS * scale))
                .flex_none()
                .text_color(fg),
        )
        .child(div().whitespace_nowrap().child(spec.label));

    if spec.disabled {
        btn = btn
            .opacity(tokens::OPACITY_DISABLED)
            .a11y_synthetic_children(|tree| tree.parent_node().set_disabled());
    } else {
        let key_act = on_activate.clone();
        btn = btn
            .keyboard_control(theme)
            .map(|btn| {
                if primary {
                    btn.hover(move |s| s.bg(primary_hover).border_color(primary_hover))
                } else {
                    btn.control_states(theme.raised, false)
                }
            })
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(move |_: &ClickEvent, window, cx| on_activate(window, cx))
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space")
                    && !event.keystroke.modifiers.modified()
                {
                    key_act(window, cx);
                    cx.stop_propagation();
                }
            });
    }
    btn
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ButtonLook {
    Outline,
    Ghost,
    Primary,
}

/// Stable's `size="xs"` button with a label. `id` is also its debug selector.
fn compact_button(
    id: &'static str,
    look: ButtonLook,
    icon: Option<&'static str>,
    label: String,
    disabled: bool,
    layout: AssistantSectionLayout,
    on_activate: impl Fn(&mut Window, &mut App) + Clone + 'static,
) -> AnyElement {
    let theme = layout.theme;
    let scale = layout.scale;
    let (bg, ink, border, hover) = match look {
        ButtonLook::Outline => (
            gpui::transparent_black(),
            theme.text,
            theme.strong_border,
            theme.raised.hover,
        ),
        ButtonLook::Ghost => (
            gpui::transparent_black(),
            theme.text,
            gpui::transparent_black(),
            theme.raised.hover,
        ),
        ButtonLook::Primary => (
            theme.primary,
            theme.chrome,
            theme.primary,
            theme.primary.opacity(0.9),
        ),
    };
    div()
        .id(id)
        .debug_selector(move || id.into())
        .role(Role::Button)
        .aria_label(SharedString::from(label.clone()))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(px(tokens::SPACE_SM * scale))
        .h(px(tokens::CONTROL_HEIGHT_XS * scale))
        .px(px(tokens::SPACE_3XL * scale))
        .rounded(px(tokens::CONTROL_RADIUS))
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
        .font_weight(FontWeight::MEDIUM)
        .text_color(ink)
        .children(
            icon.map(|icon| crate::ui::motion::icon(icon, px(tokens::ICON_SIZE_XS * scale), ink)),
        )
        .child(div().whitespace_nowrap().child(label))
        .when(disabled, |d| {
            d.opacity(tokens::OPACITY_DISABLED)
                .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
        })
        .when(!disabled, |d| {
            d.keyboard_control(theme)
                .hover(move |s| s.bg(hover))
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(move |_: &ClickEvent, window, cx| on_activate(window, cx))
        })
        .into_any_element()
}

/// Renders EVB Assistant (panel toggle + Providers split manager) and External MCP sections.
pub(super) fn render_sections(
    state: &Entity<AssistantSettingsState>,
    query: &str,
    layout: AssistantSectionLayout,
    cx: &App,
) -> Vec<AnyElement> {
    let mut sections = Vec::new();
    if matches_assistant_query(query, cx) {
        sections.push(render_assistant_band(state, layout, cx));
    }
    if matches_mcp_query(query, cx) {
        sections.push(render_mcp_band(state, !query.trim().is_empty(), layout, cx));
    }
    sections
}

fn render_assistant_band(
    state: &Entity<AssistantSettingsState>,
    layout: AssistantSectionLayout,
    cx: &App,
) -> AnyElement {
    let active = &cx.global::<Settings>().active;
    let strings = &active.strings;
    let theme = layout.theme;
    let scale = layout.scale;
    let split = assistant_split_layout(layout.main_width, scale);

    let title = strings.text("settings.assistantPanel").to_owned();
    let status_heading = strings
        .text(if active.assistant {
            "settings.assistantPanelStatusEnabled"
        } else {
            "settings.assistantPanelStatusDisabled"
        })
        .to_owned();
    let panel_desc = strings
        .text("settings.assistantPanelDescription")
        .to_owned();
    let toggle_label = strings.text("settings.assistantPanelToggle").to_owned();

    let panel_card = div()
        .id("settings-assistant-panel-card")
        .flex()
        .when(layout.two_col, |d| {
            d.flex_row()
                .items_start()
                .justify_between()
                .gap(px(tokens::SPACE_9XL * scale))
        })
        .when(!layout.two_col, |d| {
            d.flex_col().gap(px(tokens::SPACE_6XL * scale))
        })
        .w_full()
        .max_w(px(tokens::CONTENT_WIDTH_LG * scale))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(tokens::SPACE_XS * scale))
                .child(
                    div()
                        .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text)
                        .child(status_heading),
                )
                .child(
                    div()
                        .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                        .text_color(theme.muted)
                        .whitespace_normal()
                        .child(panel_desc),
                ),
        )
        .child(
            div().flex_none().child(
                Switch::new("settings-assistant-panel", active.assistant)
                    .size(SwitchSize::Sm)
                    .label(toggle_label)
                    .disabled(!layout.editable)
                    .on_change(move |checked, _, cx| {
                        if can_edit_settings(cx) {
                            Settings::set_preference(
                                PreferenceEdit::AssistantPanelEnabled(checked),
                                cx,
                            );
                            if checked && cx.has_global::<Assistant>() {
                                runtime::probe_enabled(cx);
                            }
                        }
                    }),
            ),
        );

    let assistant = cx.try_global::<Assistant>();
    let instances = instances(cx);
    let any_checking = assistant.is_some_and(|a| {
        a.catalogs
            .values()
            .any(|catalog| matches!(catalog, Catalog::Checking))
    });
    let last_checked =
        assistant.and_then(|a| a.statuses.values().map(|status| status.checked).max());
    // A file this version cannot read is not changed either.
    let editable = layout.editable && assistant.is_some_and(|a| a.instances_error.is_none());
    let layout = AssistantSectionLayout { editable, ..layout };
    let error = state
        .read(cx)
        .error
        .clone()
        .or_else(|| assistant.and_then(|a| a.instances_error.clone()));

    let selected_id = {
        let wanted = state.read(cx).selected_instance_id.as_deref();
        wanted
            .filter(|id| instances.iter().any(|inst| inst.id == *id))
            .map(str::to_owned)
            .or_else(|| instances.first().map(|inst| inst.id.clone()))
    };
    let selected_for_refresh = selected_id.clone();
    let add_label = strings.text("assistant.addProvider").to_owned();
    let open_add = act(state, |s, window, cx| s.open_add(window, cx));
    let open_add_header = open_add.clone();

    let spin_checking = runtime::checking_indicator_shown(cx);
    let providers_header = div()
        .id("settings-assistant-providers-header")
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(tokens::SPACE_6XL * scale))
        .w_full()
        .pt(px(tokens::SPACE_3XL * scale))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(tokens::SPACE_SM * scale))
                .child(
                    div()
                        .id("settings-assistant-providers-heading")
                        .heading(3)
                        .aria_label(strings.text("assistant.providers").to_owned())
                        .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text)
                        .child(strings.text("assistant.providers").to_owned()),
                )
                .child(
                    div()
                        .debug_selector(|| "settings-providers-add".into())
                        .child(
                            ghost_icon(
                                "settings-providers-add",
                                "ph:plus",
                                add_label.clone(),
                                layout,
                            )
                            .on_click(move |_, window, cx| open_add_header(window, cx)),
                        ),
                ),
        )
        .child(compact_button(
            "settings-assistant-refresh-all",
            ButtonLook::Ghost,
            Some(if any_checking && spin_checking {
                "ph:circle-notch"
            } else {
                "ph:arrows-clockwise"
            }),
            refresh_label(any_checking, last_checked, strings),
            any_checking,
            layout,
            move |_, cx| refresh_all_providers(selected_for_refresh.clone(), cx),
        ));

    let error_banner = error.map(|error| {
        div()
            .id("settings-assistant-instances-error")
            .debug_selector(|| "settings-assistant-instances-error".into())
            .message(Voice::Alert, error.clone())
            .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
            .text_color(theme.error)
            .whitespace_normal()
            .child(error)
    });

    let mut rail_content = div()
        .id("settings-assistant-rail-list")
        .role(Role::List)
        .aria_label(strings.text("assistant.providers").to_owned())
        .flex()
        .flex_col()
        .w_full()
        .min_w_0();
    for (index, instance) in instances.iter().enumerate() {
        rail_content = rail_content.child(render_rail_row(
            state,
            instance,
            &instances,
            index,
            selected_id.as_deref() == Some(instance.id.as_str()),
            layout,
            cx,
        ));
    }
    rail_content = rail_content.child(
        div()
            .id("settings-providers-add-row")
            .debug_selector(|| "settings-providers-add-row".into())
            .role(Role::Button)
            .aria_label(add_label.clone())
            .flex()
            .items_center()
            .gap(px(tokens::SPACE_6XL * scale))
            .w_full()
            .p(px(tokens::SPACE_9XL * scale))
            .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
            .text_color(theme.muted)
            .child(
                svg()
                    .path("ph:plus")
                    .size(px(tokens::ICON_SIZE_XS * scale))
                    .flex_none()
                    .text_color(theme.muted),
            )
            .child(add_label)
            .when(!layout.editable, |d| {
                d.opacity(tokens::OPACITY_DISABLED)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            })
            .when(layout.editable, |d| {
                d.keyboard_control(theme)
                    .control_states(theme.raised.lifting(theme.text), false)
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(move |_, window, cx| open_add(window, cx))
            }),
    );

    let selected_instance = selected_id
        .as_deref()
        .and_then(|id| instances.iter().find(|inst| inst.id == id));
    let detail_width = if split {
        (layout.main_width - tokens::ASSISTANT_PROVIDER_RAIL_WIDTH * scale).max(0.0)
    } else {
        layout.main_width
    };
    let detail_inner = render_provider_detail(state, selected_instance, detail_width, layout, cx);

    let read = state.read(cx);
    let (cell, page) = (read.split.clone(), read.page_scroll.clone());
    let sticky = if split {
        cell.get().sticky(&page)
    } else {
        px(0.)
    };
    let rail_cell = cell.clone();
    let rail = div()
        .debug_selector(|| "settings-assistant-rail".into())
        .min_w_0()
        .when(split, |d| {
            d.w(px(tokens::ASSISTANT_PROVIDER_RAIL_WIDTH * scale))
                .flex_none()
        })
        .when(!split, |d| {
            d.w_full().border_b_1().border_color(theme.border)
        })
        .child(
            div()
                .relative()
                .top(sticky)
                .child(
                    canvas(
                        move |bounds, _, _| {
                            rail_cell.set(Split {
                                rail: bounds.size.height,
                                ..rail_cell.get()
                            });
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                )
                .child(rail_content),
        );
    let detail = div()
        .debug_selector(|| "settings-assistant-detail".into())
        .flex_1()
        .min_w_0()
        .when(split, |d| d.border_l_1().border_color(theme.border))
        .when(!split, |d| d.w_full())
        .child(detail_inner);
    let split_host = div()
        .id("settings-assistant-split")
        .relative()
        .flex()
        .when(split, |d| d.flex_row().items_stretch())
        .when(!split, |d| d.flex_col())
        .w_full()
        .min_w_0()
        .border_y_1()
        .border_color(theme.border)
        .child(
            canvas(
                move |bounds, _, _| {
                    cell.set(Split {
                        top: bounds.top() - page.bounds().top() - page.offset().y,
                        height: bounds.size.height,
                        ..cell.get()
                    });
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0(),
        )
        .child(rail)
        .child(detail);

    div()
        .id("settings-section-assistant")
        .flex()
        .flex_col()
        .gap(px(tokens::SPACE_9XL * scale))
        .w_full()
        .max_w(px(tokens::CONTENT_WIDTH_XL * scale))
        .py(px(tokens::SPACE_15XL * scale))
        .child(
            div()
                .id("settings-section-assistant-heading")
                .heading(2)
                .aria_label(title.clone())
                .font_family(layout.display_font)
                .text_size(px(tokens::TEXT_SIZE_TITLE_LG * scale))
                .font_weight(FontWeight::NORMAL)
                .text_color(theme.strong)
                .child(title),
        )
        .child(panel_card)
        .child(providers_header)
        .children(error_banner)
        .child(split_host)
        .into_any_element()
}

/// One provider of the list: its name and state, and the switch beside them.
fn render_rail_row(
    state: &Entity<AssistantSettingsState>,
    instance: &Instance,
    all_instances: &[Instance],
    index: usize,
    selected: bool,
    layout: AssistantSectionLayout,
    cx: &App,
) -> AnyElement {
    let theme = layout.theme;
    let scale = layout.scale;
    let active = &cx.global::<Settings>().active;
    let strings = &active.strings;
    let empty_statuses = std::collections::HashMap::new();
    let statuses = cx
        .try_global::<Assistant>()
        .map_or(&empty_statuses, |a| &a.statuses);
    let name = crate::assistant::providers::clear_label(instance, all_instances, statuses, false);
    let status = provider_status(instance, cx.try_global::<Assistant>(), strings);
    let named = |key| strings.text(key).replace("{name}", &name);
    let row_debug = format!("settings-provider-row-{}", instance.id);
    let switch_debug = format!("settings-provider-switch-{}", instance.id);
    let select_id = instance.id.clone();
    let select = act(state, move |s, window, cx| {
        s.select(select_id.clone(), window, cx)
    });
    let toggle_id = instance.id.clone();
    let toggle = state.clone();
    div()
        .id(("settings-provider-item", index))
        .role(Role::ListItem)
        .aria_label(name.clone())
        .flex()
        .items_center()
        .gap(px(tokens::SPACE_SM * scale))
        .w_full()
        .min_w_0()
        .min_h(px(tokens::ASSISTANT_PROVIDER_RAIL_ROW_MIN_HEIGHT * scale))
        .pr(px(tokens::SPACE_9XL * scale))
        .border_b_1()
        .border_color(theme.border.opacity(0.55))
        .control_states(theme.bar, selected)
        .child(
            div()
                .id(("settings-provider-row", index))
                .debug_selector(move || row_debug)
                .role(Role::Button)
                .aria_label(named("assistant.selectProvider"))
                .aria_toggled(Toggled::from(selected))
                .keyboard_control(theme)
                .flex()
                .items_center()
                .gap(px(tokens::SPACE_6XL * scale))
                .flex_1()
                .self_stretch()
                .min_w_0()
                .pl(px(tokens::SPACE_9XL * scale))
                .pr(px(tokens::SPACE_SM * scale))
                .py(px(tokens::SPACE_6XL * scale))
                .when(!instance.enabled && !selected, |d| {
                    d.opacity(tokens::OPACITY_MUTED)
                })
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(move |_: &ClickEvent, window, cx| select(window, cx))
                .child(settings_icon(instance, layout))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(tokens::SPACE_3XS * scale))
                        .child(
                            div()
                                .flex()
                                .items_baseline()
                                .gap(px(tokens::SPACE_3XL * scale))
                                .min_w_0()
                                .child(row_title(name.clone(), layout).min_w_0().truncate())
                                .children(version_label(instance, layout, cx)),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(tokens::SPACE_SM * scale))
                                .min_w_0()
                                .child(
                                    div()
                                        .size(px(tokens::SPACE_LG * scale))
                                        .rounded_full()
                                        .flex_none()
                                        .bg(tone_dot_color(status.tone, theme, active.dark)),
                                )
                                .child(hint(status.headline, layout).min_w_0().flex_1().truncate()),
                        ),
                ),
        )
        .child(
            div()
                .debug_selector(move || switch_debug)
                .flex_none()
                .child(
                    Switch::new(("settings-provider-switch", index), instance.enabled)
                        .size(SwitchSize::Sm)
                        .accessibility_label(named("assistant.enableProvider"))
                        .disabled(!layout.editable)
                        .on_change(move |enabled, window, cx| {
                            toggle
                                .update(cx, |s, cx| s.set_enabled(&toggle_id, enabled, window, cx));
                        }),
                ),
        )
        .into_any_element()
}

/// A handler that changes the provider manager's state.
fn act<F>(
    state: &Entity<AssistantSettingsState>,
    change: F,
) -> impl Fn(&mut Window, &mut App) + Clone + 'static
where
    F: Fn(&mut AssistantSettingsState, &mut Window, &mut Context<AssistantSettingsState>)
        + Clone
        + 'static,
{
    let state = state.clone();
    move |window, cx| state.update(cx, |state, cx| change(state, window, cx))
}

/// Enter commits and Escape stays inside a field of the provider manager,
/// instead of clearing the page's own search.
fn field_keys<E: gpui::InteractiveElement>(
    element: E,
    commit: impl Fn(&mut Window, &mut App) + 'static,
    cancel: impl Fn(&mut Window, &mut App) + 'static,
) -> E {
    let (commit, cancel) = (Rc::new(commit), Rc::new(cancel));
    let (commit_secret, cancel_secret) = (commit.clone(), cancel.clone());
    element
        .on_action(move |_: &field::CommitSearch, window, cx| {
            commit(window, cx);
            cx.stop_propagation();
        })
        .on_action(move |_: &field::CommitPassword, window, cx| {
            commit_secret(window, cx);
            cx.stop_propagation();
        })
        .on_action(move |_: &field::CancelSearch, window, cx| {
            cancel(window, cx);
            cx.stop_propagation();
        })
        .on_action(move |_: &field::CancelPassword, window, cx| {
            cancel_secret(window, cx);
            cx.stop_propagation();
        })
}

/// An icon button without a frame, as Stable's `variant="ghost" size="xs"`.
fn ghost_icon(
    id: impl Into<gpui::ElementId>,
    icon: &'static str,
    label: impl Into<SharedString>,
    layout: AssistantSectionLayout,
) -> IconButton {
    IconButton::new(id, icon, label)
        .size(px(tokens::CONTROL_HEIGHT_XS * layout.scale))
        .icon_size(px(tokens::ICON_SIZE_XS * layout.scale))
        .icon_color(layout.theme.text)
        .disabled(!layout.editable)
}

/// The lock of a value that can be kept as a secret.
fn secret_toggle(
    id: impl Into<gpui::ElementId>,
    secret: bool,
    configured: bool,
    layout: AssistantSectionLayout,
    strings: &Strings,
) -> IconButton {
    let state = strings.text(if secret {
        "assistant.sensitiveStored"
    } else {
        "assistant.plainText"
    });
    ghost_icon(
        id,
        if secret { "ph:lock" } else { "ph:lock-open" },
        strings.text("assistant.secret").to_owned(),
        layout,
    )
    .tooltip_text(state.to_owned())
    .pressed(secret)
    .icon_color(layout.theme.text)
    .bg(gpui::transparent_black())
    .disabled(!layout.editable || configured)
}

/// `SettingsAgentAccentSwatches.vue`: `ACCENTS` as round buttons.
const ACCENTS: [&str; 8] = [
    "#2563eb", "#0891b2", "#059669", "#d97706", "#dc2626", "#7c3aed", "#db2777", "#475569",
];

fn swatches(
    prefix: &'static str,
    selected: Option<&str>,
    layout: AssistantSectionLayout,
    on_select: impl Fn(&'static str, &mut Window, &mut App) + Clone + 'static,
) -> Vec<AnyElement> {
    let theme = layout.theme;
    ACCENTS
        .iter()
        .enumerate()
        .map(|(index, color)| {
            let fill = provider_icon::accent_colors(color).map_or(theme.muted, |c| c.0);
            let on_select = on_select.clone();
            let active = selected == Some(*color);
            let size = px((tokens::SPACE_15XL - 4.0) * layout.scale);
            swatch::swatch((prefix, index), Some(fill), active, size, theme)
                .debug_selector(move || format!("{prefix}-{index}"))
                .role(Role::Button)
                .aria_label(*color)
                .aria_toggled(Toggled::from(active))
                .focusable()
                .tab_stop(true)
                .m(px(2.0 * layout.scale))
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(move |_, window, cx| on_select(color, window, cx))
                .into_any_element()
        })
        .collect()
}

fn hint(text: impl Into<SharedString>, layout: AssistantSectionLayout) -> gpui::Div {
    div()
        .text_size(px(tokens::TEXT_SIZE_KICKER * layout.scale))
        .text_color(layout.theme.muted)
        .whitespace_normal()
        .child(text.into())
}

fn row_title(text: impl Into<SharedString>, layout: AssistantSectionLayout) -> gpui::Div {
    div()
        .text_size(px(tokens::TEXT_SIZE_BODY_SM * layout.scale))
        .font_weight(FontWeight::MEDIUM)
        .text_color(layout.theme.text)
        .child(text.into())
}

fn section(
    id: &'static str,
    heading: Option<&str>,
    layout: AssistantSectionLayout,
) -> gpui::Stateful<gpui::Div> {
    let scale = layout.scale;
    div()
        .id(id)
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .when_some(heading, |d, heading| {
            d.pt(px(tokens::SPACE_12XL * scale))
                .border_t_1()
                .border_color(layout.theme.border)
                .child(
                    row_title(heading.to_owned(), layout)
                        .font_weight(FontWeight::SEMIBOLD)
                        .pb(px(tokens::SPACE_3XL * scale)),
                )
        })
}

/// `.detail-row`: the name and hint of a setting beside its control, stacked
/// in a narrow pane. `control` is the width it takes at most.
#[allow(clippy::too_many_arguments)]
fn detail_row(
    id: &str,
    label: &str,
    hint_text: Option<&str>,
    control: AnyElement,
    width: f32,
    first: bool,
    two_col: bool,
    layout: AssistantSectionLayout,
) -> AnyElement {
    let scale = layout.scale;
    let copy = format!("settings-{id}-copy");
    let value = format!("settings-{id}-value");
    div()
        .flex()
        .w_full()
        .min_w_0()
        .py(px(tokens::SPACE_6XL * scale))
        .when(first, |d| d.pt_0())
        .when(!first, |d| {
            d.border_t_1()
                .border_color(layout.theme.border.opacity(0.6))
        })
        .when(two_col, |d| {
            d.items_center()
                .justify_between()
                .gap(px(tokens::SPACE_9XL * scale))
        })
        .when(!two_col, |d| {
            d.flex_col().gap(px(tokens::SPACE_3XL * scale))
        })
        .child(
            div()
                .debug_selector(move || copy)
                .flex()
                .flex_col()
                .gap(px(tokens::SPACE_3XS * scale))
                .min_w_0()
                .when(two_col, |d| d.flex_1())
                .child(row_title(label.to_owned(), layout))
                .children(hint_text.map(|text| hint(text.to_owned(), layout))),
        )
        .child(
            div()
                .debug_selector(move || value)
                .flex()
                .items_center()
                .gap(px(tokens::SPACE_SM * scale))
                .min_w_0()
                .when(two_col, |d| d.w(px(width * scale)).flex_none())
                .when(!two_col, |d| d.w_full())
                .child(control),
        )
        .into_any_element()
}

fn render_provider_detail(
    state: &Entity<AssistantSettingsState>,
    instance: Option<&Instance>,
    detail_width: f32,
    layout: AssistantSectionLayout,
    cx: &App,
) -> AnyElement {
    let scale = layout.scale;
    let active = &cx.global::<Settings>().active;
    let strings = &active.strings;
    let read = state.read(cx);
    let detail = read
        .detail
        .as_ref()
        .filter(|d| instance.is_some_and(|i| i.id == d.seen.id));
    let (Some(instance), Some(detail)) = (instance, detail) else {
        return div()
            .id("settings-assistant-detail-empty")
            .flex_1()
            .min_w_0()
            .p(px(tokens::SPACE_12XL * scale))
            .child(hint(
                strings.text("assistant.instanceMissing").to_owned(),
                layout,
            ))
            .into_any_element();
    };
    let two_col = detail_width >= DETAIL_TWO_COL_MIN_WIDTH * scale;
    let assistant = cx.try_global::<Assistant>();
    let catalog = assistant.and_then(|a| a.catalogs.get(&instance.id));
    div()
        .id("settings-assistant-detail-body")
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .gap(px(tokens::SPACE_12XL * scale))
        .px(px(tokens::SPACE_12XL * scale))
        .pb(px(tokens::SPACE_10XL * scale))
        .child(render_detail_header(
            state,
            instance,
            version_label(instance, layout, cx),
            layout,
            strings,
            cx,
        ))
        .child(render_status_section(
            state,
            read,
            instance,
            detail,
            two_col,
            active.dark,
            layout,
            cx,
        ))
        .child(render_runtime_section(
            state, instance, detail, two_col, layout, cx,
        ))
        .child(render_environment_section(state, read, detail, layout, cx))
        .child(render_models_section(
            state, read, instance, detail, catalog, two_col, layout, cx,
        ))
        .into_any_element()
}

fn render_detail_header(
    state: &Entity<AssistantSettingsState>,
    instance: &Instance,
    version: Option<gpui::Div>,
    layout: AssistantSectionLayout,
    strings: &Strings,
    cx: &App,
) -> AnyElement {
    let empty_statuses = std::collections::HashMap::new();
    let (all_instances, statuses) = cx
        .try_global::<Assistant>()
        .map_or((&[][..], &empty_statuses), |a| {
            (a.instances.as_deref().unwrap_or(&[]), &a.statuses)
        });
    let title = crate::assistant::providers::clear_label(instance, all_instances, statuses, false);
    let theme = layout.theme;
    let scale = layout.scale;
    let confirm = act(state, |s, window, cx| s.confirm_remove(window, cx));
    // A default slot always exists: it is reset, once it was changed.
    let action = if !instance.is_default_slot() {
        Some(
            ghost_icon(
                "settings-provider-delete",
                "ph:trash",
                strings.text("assistant.deleteInstance").to_owned(),
                layout,
            )
            .icon_color(theme.error),
        )
    } else if instance.customized {
        Some(
            ghost_icon(
                "settings-provider-reset",
                "ph:arrow-counter-clockwise",
                strings.text("assistant.resetProvider").to_owned(),
                layout,
            )
            .tooltip_text(strings.text("assistant.resetProviderTooltip").to_owned()),
        )
    } else {
        None
    };
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(tokens::SPACE_6XL * scale))
        .min_h(px((tokens::CONTROL_HEIGHT_XS
            + tokens::SPACE_10XL
            + tokens::SPACE_6XL)
            * scale))
        .pt(px(tokens::SPACE_10XL * scale))
        .pb(px(tokens::SPACE_6XL * scale))
        .border_b_1()
        .border_color(theme.border)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(tokens::SPACE_3XL * scale))
                .min_w_0()
                .child(settings_icon(instance, layout))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(tokens::TEXT_SIZE_BODY * scale))
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme.text)
                        .child(title),
                )
                .children(version),
        )
        .children(action.map(|button| {
            div()
                .debug_selector(|| "settings-provider-remove".into())
                .child(button.on_remove(move |_, window, cx| confirm(window, cx)))
        }))
        .into_any_element()
}

/// The provider's mark, with initials once the instance has an accent colour.
fn settings_icon(instance: &Instance, layout: AssistantSectionLayout) -> AnyElement {
    let badge = match instance.accent_color {
        Some(_) => provider_icon::instance_initials(&instance.label()),
        None => String::new(),
    };
    provider_icon::render_provider_icon(
        instance.driver,
        &badge,
        instance.accent_color.as_deref(),
        tokens::ICON_SIZE_MD * layout.scale,
        layout.theme,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_status_section(
    state: &Entity<AssistantSettingsState>,
    read: &AssistantSettingsState,
    instance: &Instance,
    detail: &Detail,
    two_col: bool,
    dark: bool,
    layout: AssistantSectionLayout,
    cx: &App,
) -> AnyElement {
    let theme = layout.theme;
    let scale = layout.scale;
    let strings = &cx.global::<Settings>().active.strings;
    let status = provider_status(instance, cx.try_global::<Assistant>(), strings);
    let checking = status.tone == ProviderTone::Checking;
    let resolved: Vec<String> = [&instance.binary_path, &instance.home_path]
        .into_iter()
        .flatten()
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    let refresh_instance = instance.clone();
    let spin_checking = runtime::checking_indicator_shown(cx);
    let refresh = compact_button(
        "settings-provider-refresh",
        ButtonLook::Outline,
        Some(if checking && spin_checking {
            "ph:circle-notch"
        } else {
            "ph:arrows-clockwise"
        }),
        strings.text("assistant.refresh").to_owned(),
        checking,
        layout,
        move |_, cx| refresh_single_provider(refresh_instance.clone(), cx),
    );

    let color = instance.accent_color.as_deref();
    let accent_label = strings.text("assistant.accentColor").to_owned();
    let popover = read.accent_popover.clone();
    let trigger = div()
        .id("settings-provider-accent")
        .debug_selector(|| "settings-provider-accent".into())
        .role(Role::Button)
        .aria_label(accent_label.clone())
        .aria_expanded(popover.read(cx).is_open())
        .keyboard_control(theme)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(tokens::CONTROL_HEIGHT_SM * scale))
        .rounded(px(tokens::RADIUS_MD))
        .border_1()
        .border_color(theme.border)
        .map(|d| match color.and_then(provider_icon::accent_colors) {
            Some((fill, _)) => d.bg(fill),
            None => d.control_states(theme.raised, false).child(
                svg()
                    .path("ph:plus")
                    .size(px(tokens::ICON_SIZE_SM * scale))
                    .text_color(theme.muted),
            ),
        })
        .when(layout.editable, |d| {
            let popover = popover.clone();
            d.on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(move |_, window, cx| {
                    popover.update(cx, |popover, cx| popover.toggle(window, cx));
                })
        });
    let pick_state = state.clone();
    let colors = swatches(
        "settings-accent-swatch",
        color,
        layout,
        move |color, window, cx| {
            pick_state.update(cx, |s, cx| s.set_accent(Some(color.into()), window, cx));
        },
    );
    let mut swatch_rows = colors.into_iter();
    let close = read.accent_popover.clone();
    let content = field_keys(
        div(),
        act(state, |s, window, cx| s.commit_accent(window, cx)),
        move |window, cx| close.update(cx, |popover, cx| popover.close(true, window, cx)),
    )
    .flex()
    .flex_col()
    .gap(px(tokens::SPACE_3XL * scale))
    .p(px(tokens::SPACE_6XL * scale))
    .w(px(tokens::ASSISTANT_ACCENT_POPOVER_WIDTH * scale))
    .font_family(ui::FONT)
    .children((0..2).map(|_| {
        div()
            .flex()
            .justify_around()
            .children(swatch_rows.by_ref().take(4).collect::<Vec<_>>())
    }))
    .child(
        ui::text_field(
            &detail.accent,
            "settings-provider-accent-hex",
            "#2563eb",
            cx,
        )
        .compact(),
    )
    .children(color.map(|_| {
        div().flex().child(compact_button(
            "settings-provider-accent-clear",
            ButtonLook::Ghost,
            Some("ph:x"),
            strings.text("assistant.clearAccentColor").to_owned(),
            false,
            layout,
            act(state, |s, window, cx| s.set_accent(None, window, cx)),
        ))
    }));
    let accent = ui::popover(
        &read.accent_popover,
        "settings-provider-accent-popover",
        accent_label,
        trigger,
        content,
        cx,
    )
    .align(ui::PopoverAlign::End)
    .offset(px(6.0 * scale));

    section("settings-provider-status", None, layout)
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(tokens::SPACE_3XL * scale))
                .pb(px(tokens::SPACE_6XL * scale))
                .child(row_title(
                    strings.text("assistant.status").to_owned(),
                    layout,
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(tokens::SPACE_3XL * scale))
                        .child(
                            div()
                                .size(px(tokens::SPACE_3XL * scale))
                                .rounded_full()
                                .flex_none()
                                .bg(tone_dot_color(status.tone, theme, dark)),
                        )
                        .child(row_title(status.headline, layout).font_weight(FontWeight::NORMAL)),
                )
                // An empty line keeps the button below in place until there is a message.
                .when(status.message.is_none(), |d| {
                    d.child(hint("\u{a0}", layout))
                })
                .children(status.message.map(|message| {
                    hint(message.clone(), layout)
                        .id("settings-provider-status-message")
                        .message(
                            if matches!(status.tone, ProviderTone::Warning | ProviderTone::Error) {
                                Voice::Alert
                            } else {
                                Voice::Status
                            },
                            message,
                        )
                }))
                .when(!resolved.is_empty(), |d| {
                    d.child(hint(resolved.join(" · "), layout).font_family(mono_font(cx)))
                })
                .child(div().flex().pt(px(tokens::SPACE_SM * scale)).child(refresh)),
        )
        .child(detail_row(
            "display-name",
            strings.text("assistant.displayName"),
            None,
            div()
                .flex()
                .items_center()
                .gap(px(tokens::SPACE_SM * scale))
                .w_full()
                .min_w_0()
                .child(accent)
                .child(setting_field(
                    state,
                    detail,
                    instance.driver,
                    Setting::DisplayName,
                    "",
                    layout,
                    cx,
                ))
                .into_any_element(),
            288.0,
            false,
            two_col,
            layout,
        ))
        .into_any_element()
}

/// The input of one plain setting; Enter commits it.
fn setting_field(
    state: &Entity<AssistantSettingsState>,
    detail: &Detail,
    driver: Driver,
    setting: Setting,
    placeholder: &str,
    layout: AssistantSectionLayout,
    cx: &App,
) -> AnyElement {
    let placeholder = if placeholder.is_empty() {
        setting.placeholder(driver)
    } else {
        placeholder
    };
    field_keys(
        div(),
        act(state, move |s, _, cx| s.commit(setting, cx)),
        |_, _| {},
    )
    .flex_1()
    .min_w_0()
    .when(setting != Setting::DisplayName, |d| {
        d.font_family(mono_font(cx))
    })
    .child(
        ui::text_field(
            detail.field(setting),
            setting.id(),
            placeholder.to_owned(),
            cx,
        )
        .small()
        .disabled(!layout.editable),
    )
    .into_any_element()
}

fn render_runtime_section(
    state: &Entity<AssistantSettingsState>,
    instance: &Instance,
    detail: &Detail,
    two_col: bool,
    layout: AssistantSectionLayout,
    cx: &App,
) -> AnyElement {
    let strings = &cx.global::<Settings>().active.strings;
    let driver = instance.driver;
    let configured = args_configured(instance, cx);
    let stored = strings.text("assistant.secretConfigured");
    let mut rows = section(
        "settings-provider-runtime",
        Some(strings.text("assistant.runtime")),
        layout,
    );
    let settings = Setting::ALL
        .into_iter()
        .filter(|s| *s != Setting::DisplayName && s.applies(driver));
    for (index, setting) in settings.enumerate() {
        let secret = setting == Setting::LaunchArgs;
        let kept = secret && configured;
        let input = setting_field(
            state,
            detail,
            driver,
            setting,
            if kept { stored } else { "" },
            layout,
            cx,
        );
        let control = div()
            .flex()
            .items_center()
            .gap(px(tokens::SPACE_SM * layout.scale))
            .w_full()
            .min_w_0()
            .child(input)
            .when(secret, |d| {
                let toggle = act(state, |s, _, cx| s.toggle_secret_args(cx));
                d.child(
                    secret_toggle(
                        "settings-args-secret",
                        detail.secret_args,
                        kept,
                        layout,
                        strings,
                    )
                    .on_click(move |_, window, cx| toggle(window, cx)),
                )
            })
            .when(kept, |d| {
                let clear = act(state, |s, _, cx| s.clear_args(cx));
                d.child(
                    ghost_icon(
                        "settings-args-clear",
                        "ph:x",
                        strings.text("assistant.clearLaunchArgs").to_owned(),
                        layout,
                    )
                    .icon_color(layout.theme.error)
                    .disabled(state.read(cx).storing)
                    .on_click(move |_, window, cx| clear(window, cx)),
                )
            });
        let control = if let Some(error) = detail.args_error.as_ref().filter(|_| secret) {
            div()
                .flex()
                .flex_col()
                .w_full()
                .child(control)
                .child(
                    hint(error.render(strings), layout)
                        .id("settings-launch-args-error")
                        .debug_selector(|| "settings-launch-args-error".into())
                        .message(Voice::Alert, error.render(strings))
                        .text_color(layout.theme.error),
                )
                .into_any_element()
        } else {
            control.into_any_element()
        };
        let hint = if kept {
            Some(stored)
        } else {
            setting.hint(driver).map(|key| strings.text(key))
        };
        rows = rows.child(detail_row(
            setting.id().trim_start_matches("settings-"),
            strings.text(setting.label(driver)),
            hint,
            control,
            if secret { 288.0 } else { 256.0 },
            index == 0,
            two_col,
            layout,
        ));
    }
    rows.into_any_element()
}

fn render_environment_section(
    state: &Entity<AssistantSettingsState>,
    read: &AssistantSettingsState,
    detail: &Detail,
    layout: AssistantSectionLayout,
    cx: &App,
) -> AnyElement {
    let theme = layout.theme;
    let scale = layout.scale;
    let strings = &cx.global::<Settings>().active.strings;
    let mut rows = section(
        "settings-provider-environment",
        Some(strings.text("assistant.environment")),
        layout,
    )
    .child(
        div()
            .flex()
            .items_start()
            .justify_between()
            .gap(px(tokens::SPACE_6XL * scale))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(tokens::SPACE_3XS * scale))
                    .child(row_title(
                        strings.text("assistant.environmentVariables").to_owned(),
                        layout,
                    ))
                    .child(hint(
                        strings.text("assistant.environmentDescription").to_owned(),
                        layout,
                    )),
            )
            .child(compact_button(
                "settings-env-add",
                ButtonLook::Outline,
                Some("ph:plus"),
                strings.text("assistant.addEnvironment").to_owned(),
                !layout.editable,
                layout,
                act(state, |s, window, cx| s.add_variable(window, cx)),
            )),
    )
    // Always laid out, so a message never moves the rows below it.
    .child(
        hint(read.environment_error.clone().unwrap_or_default(), layout)
            .id("settings-provider-environment-error")
            .debug_selector(|| "settings-provider-environment-error".into())
            .message(
                Voice::Alert,
                read.environment_error.clone().unwrap_or_default(),
            )
            .my(px(tokens::SPACE_3XL * scale))
            .min_h(px(tokens::TEXT_SIZE_KICKER
                * tokens::LINE_HEIGHT_TEXT
                * scale))
            .text_color(theme.error),
    );
    for (index, row) in detail.rows.iter().enumerate() {
        let id = row.id;
        let input =
            |field: &Entity<Field>, name: String, placeholder: String, grow: f32, basis: f32| {
                div()
                    .flex_grow(grow)
                    .flex_shrink(1.0)
                    .flex_basis(px(basis * scale))
                    .min_w_0()
                    .font_family(mono_font(cx))
                    .child(
                        ui::text_field(field, name, placeholder, cx)
                            .small()
                            .disabled(!layout.editable || field.read(cx).is_disabled()),
                    )
            };
        let toggle = act(state, move |s, window, cx| {
            s.toggle_variable(id, window, cx)
        });
        let remove = act(state, move |s, window, cx| {
            s.remove_variable(id, window, cx)
        });
        let value = strings.text(if row.configured {
            "assistant.secretConfigured"
        } else {
            "assistant.environmentValue"
        });
        rows = rows.child(
            field_keys(
                div(),
                act(state, |s, window, cx| s.commit_environment(window, cx)),
                |_, _| {},
            )
            .id(("settings-env-row", id))
            .debug_selector(move || format!("settings-env-row-{index}"))
            .flex()
            // Inputs share the width by these bases, never by their text.
            .flex_wrap()
            .items_center()
            .gap(px(tokens::SPACE_SM * scale))
            .py(px(tokens::SPACE_XS * scale))
            .when(index > 0, |d| {
                d.mt(px(tokens::SPACE_6XL * scale))
                    .pt(px(tokens::SPACE_6XL * scale))
                    .border_t_1()
                    .border_color(theme.border.opacity(0.55))
            })
            .child(input(
                &row.name,
                format!("settings-env-name-{index}"),
                "VARIABLE_NAME".into(),
                1.0,
                144.0,
            ))
            .child(input(
                &row.value,
                format!("settings-env-value-{index}"),
                value.into(),
                1.4,
                176.0,
            ))
            .child(
                div()
                    .debug_selector(move || format!("settings-env-secret-{index}"))
                    .child(
                        secret_toggle(
                            ("settings-env-secret", id),
                            row.secret,
                            row.configured,
                            layout,
                            strings,
                        )
                        .on_click(move |_, window, cx| toggle(window, cx)),
                    ),
            )
            .child(
                div()
                    .debug_selector(move || format!("settings-env-remove-{index}"))
                    .child(
                        ghost_icon(
                            ("settings-env-remove", id),
                            "ph:x",
                            strings.text("assistant.removeEnvironment").to_owned(),
                            layout,
                        )
                        .icon_color(theme.error)
                        .on_remove(move |_, window, cx| remove(window, cx)),
                    ),
            ),
        );
    }
    rows.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_models_section(
    state: &Entity<AssistantSettingsState>,
    read: &AssistantSettingsState,
    instance: &Instance,
    detail: &Detail,
    catalog: Option<&Catalog>,
    two_col: bool,
    layout: AssistantSectionLayout,
    cx: &App,
) -> AnyElement {
    let theme = layout.theme;
    let scale = layout.scale;
    let strings = &cx.global::<Settings>().active.strings;
    let favorites = cx
        .try_global::<Assistant>()
        .and_then(|a| a.favorites.get(&instance.id))
        .map_or(&[][..], Vec::as_slice);
    let reported = match catalog {
        Some(Catalog::Ready(models)) => models.as_slice(),
        _ => &[],
    };
    let models = settings_models(instance, reported, favorites);
    let query = read.model_filter.read(cx).text(cx).to_owned();
    let count = |shown: fn(&SettingsModelItem) -> bool| models.iter().filter(|m| shown(m)).count();
    let hidden_count = count(|m| m.is_hidden);
    let mut summary = vec![strings.count("assistant.modelCount", models.len())];
    match count(|m| m.is_favorite) {
        0 => {}
        n => summary.push(strings.count("assistant.favoriteCount", n)),
    }
    if hidden_count > 0 {
        summary.push(
            strings
                .text("assistant.hiddenCount")
                .replace("{count}", &hidden_count.to_string()),
        );
    }
    let reported_ids: Vec<String> = models
        .iter()
        .filter(|m| !m.is_custom)
        .map(|m| m.id.clone())
        .collect();
    let all_hidden = hidden_count == reported_ids.len();
    let toggle_all = (!reported_ids.is_empty()).then(|| {
        let next = if all_hidden { Vec::new() } else { reported_ids };
        compact_button(
            "settings-models-toggle-all",
            ButtonLook::Ghost,
            None,
            strings
                .text(if all_hidden {
                    "assistant.enableAllModels"
                } else {
                    "assistant.disableAllModels"
                })
                .to_owned(),
            !layout.editable,
            layout,
            act(state, move |s, _, cx| s.set_hidden(next.clone(), cx)),
        )
    });
    let toolbar = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(tokens::SPACE_3XL * scale))
        .when(models.len() > 8 || !query.is_empty(), |d| {
            d.child(
                field_keys(div(), |_, _| {}, |_, _| {}).child(
                    ui::text_field(
                        read.model_filter.read(cx).field(),
                        "settings-assistant-models-filter",
                        strings.text("assistant.filterModels").to_owned(),
                        cx,
                    )
                    .compact()
                    .width(px(tokens::ASSISTANT_MODELS_FILTER_WIDTH * scale)),
                ),
            )
        })
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(tokens::SPACE_SM * scale))
                .children(toggle_all)
                .child(
                    hint(summary.join(" · "), layout)
                        .debug_selector(|| "settings-models-summary".into()),
                ),
        )
        .when(!read.adding_model, |d| {
            d.child(div().ml_auto().child(compact_button(
                "settings-models-add",
                ButtonLook::Ghost,
                Some("ph:plus"),
                strings.text("assistant.addCustomModel").to_owned(),
                !layout.editable,
                layout,
                act(state, |s, window, cx| s.open_model_form(window, cx)),
            )))
        });

    let listed: Vec<String> = models.iter().map(|m| m.id.clone()).collect();
    let add = act(state, move |s, _, cx| s.add_model(&listed, cx));
    let cancel = act(state, |s, _, cx| s.cancel_model(cx));
    let form = read.adding_model.then(|| {
        let slug = match instance.driver {
            Driver::Codex => "gpt-6-custom",
            Driver::Claude => "claude-custom",
            Driver::Pi => "anthropic/claude-sonnet-4-5",
        };
        let input = |field: &Entity<Field>, id: &'static str, placeholder: String| {
            div()
                .min_w_0()
                .when(two_col, |d| d.flex_1())
                .child(ui::text_field(field, id, placeholder, cx).small())
        };
        field_keys(div(), add.clone(), cancel.clone())
            .flex()
            .when(two_col, |d| d.items_center())
            .when(!two_col, |d| d.flex_col())
            .gap(px(tokens::SPACE_SM * scale))
            .child(
                input(&detail.slug, "settings-model-slug", slug.into()).font_family(mono_font(cx)),
            )
            .child(input(
                &detail.name,
                "settings-model-name",
                strings.text("assistant.customModelName").to_owned(),
            ))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap(px(tokens::SPACE_SM * scale))
                    .child(compact_button(
                        "settings-model-add",
                        ButtonLook::Primary,
                        None,
                        strings.text("assistant.addModelAction").to_owned(),
                        !layout.editable,
                        layout,
                        add,
                    ))
                    .child(compact_button(
                        "settings-model-cancel",
                        ButtonLook::Ghost,
                        None,
                        strings.text("common.cancel").to_owned(),
                        false,
                        layout,
                        cancel,
                    )),
            )
    });
    let form_error = read.model_error.map(|key| {
        hint(strings.text(key).to_owned(), layout)
            .id("settings-model-error")
            .message(Voice::Alert, strings.text(key).to_owned())
            .text_color(theme.error)
    });

    let (mut starred, mut shown, mut hidden) = (Vec::new(), Vec::new(), Vec::new());
    for model in filter_models(&models, &query) {
        if model.is_favorite {
            starred.push(model);
        } else if model.is_hidden {
            hidden.push(model);
        } else {
            shown.push(model);
        }
    }
    let list = if starred.is_empty() && shown.is_empty() && hidden.is_empty() {
        hint(
            strings
                .text(if query.trim().is_empty() {
                    "assistant.noReportedModels"
                } else {
                    "assistant.noModelsFound"
                })
                .to_owned(),
            layout,
        )
        .into_any_element()
    } else {
        let all_label = (!starred.is_empty()).then_some("assistant.allModels");
        let groups = [
            (Some("assistant.favorites"), starred),
            (all_label, shown),
            (Some("assistant.hiddenModels"), hidden),
        ];
        let mut list = div()
            .id("settings-assistant-models-list")
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .border_t_1()
            .border_color(theme.border);
        let mut first = true;
        for (label, models) in groups.into_iter().filter(|(_, models)| !models.is_empty()) {
            if let Some(label) = label {
                list = list.child(
                    hint(strings.text(label).to_owned(), layout)
                        .font_weight(FontWeight::SEMIBOLD)
                        .pt(px(tokens::SPACE_6XL * scale))
                        .pb(px(tokens::SPACE_XS * scale)),
                );
                first = false;
            }
            for model in models {
                let row = render_model_row(state, instance, model, layout, cx);
                list = list.child(row.when(!first, |d| {
                    d.border_t_1().border_color(theme.border.opacity(0.45))
                }));
                first = false;
            }
        }
        list.into_any_element()
    };
    section(
        "settings-provider-models",
        Some(strings.text("assistant.modelsSection")),
        layout,
    )
    .child(
        div()
            .flex()
            .flex_col()
            .gap(px(tokens::SPACE_3XL * scale))
            .w_full()
            .child(toolbar)
            .children(form)
            .children(form_error)
            .child(list),
    )
    .into_any_element()
}

fn render_model_row(
    state: &Entity<AssistantSettingsState>,
    instance: &Instance,
    model: SettingsModelItem,
    layout: AssistantSectionLayout,
    cx: &App,
) -> gpui::Stateful<gpui::Div> {
    let theme = layout.theme;
    let scale = layout.scale;
    let active = &cx.global::<Settings>().active;
    let strings = &active.strings;
    let named = |key| format!("{}: {}", strings.text(key), model.label);
    let element =
        |action: &str| SharedString::from(format!("settings-model-{action}-{}", model.id));
    let (instance_id, model_id) = (instance.id.clone(), model.id.clone());
    let palette = crate::ui::contrast::palette(active.dark);
    let star = ghost_icon(
        element("favorite"),
        if model.is_favorite {
            "ph:star-fill"
        } else {
            "ph:star"
        },
        named(if model.is_favorite {
            "assistant.removeFavorite"
        } else {
            "assistant.addFavorite"
        }),
        layout,
    )
    .pressed(model.is_favorite)
    .bg(gpui::transparent_black())
    .icon_color(if model.is_favorite {
        rgba(palette.warning_ink).into()
    } else {
        theme.text
    })
    .on_click(move |_, _, cx| runtime::toggle_favorite(&instance_id, &model_id, cx));
    let id = model.id.clone();
    let action = if model.is_custom {
        let remove = act(state, move |s, _, cx| s.remove_model(&id, cx));
        ghost_icon(
            element("remove"),
            "ph:x",
            named("assistant.removeCustomModel"),
            layout,
        )
        .icon_color(theme.error)
        .on_remove(move |_, window, cx| remove(window, cx))
    } else {
        let mut hidden = instance.hidden_models.clone();
        if model.is_hidden {
            hidden.retain(|known| *known != id);
        } else {
            hidden.push(id);
        }
        let toggle = act(state, move |s, _, cx| s.set_hidden(hidden.clone(), cx));
        ghost_icon(
            element("hide"),
            if model.is_hidden {
                "ph:eye-slash"
            } else {
                "ph:eye"
            },
            named(if model.is_hidden {
                "assistant.showModel"
            } else {
                "assistant.hideModel"
            }),
            layout,
        )
        .pressed(model.is_hidden)
        .bg(gpui::transparent_black())
        .icon_color(theme.text)
        .on_click(move |_, window, cx| toggle(window, cx))
    };
    let show_slug = model.label != model.id;
    div()
        .id(element("row"))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(tokens::SPACE_3XL * scale))
        .py(px(tokens::SPACE_SM * scale))
        .when(model.is_hidden, |d| d.opacity(tokens::OPACITY_MUTED))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_baseline()
                .flex_1()
                .min_w_0()
                .gap(px(tokens::SPACE_SM * scale))
                .child(row_title(model.label, layout).font_weight(FontWeight::NORMAL))
                .when(show_slug, |d| {
                    d.child(
                        div()
                            .font_family(mono_font(cx))
                            .text_size(px(tokens::TEXT_SIZE_CAPTION * scale))
                            .text_color(theme.dimmed)
                            .child(model.id),
                    )
                })
                .when(model.is_custom, |d| {
                    d.child(
                        div()
                            .px(px(tokens::SPACE_SM * scale))
                            .rounded_full()
                            .border_1()
                            .border_color(theme.border)
                            .text_size(px(tokens::TEXT_SIZE_MICRO * scale))
                            .text_color(theme.muted)
                            .child(strings.text("assistant.customModelTag").to_owned()),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(tokens::SPACE_3XS * scale))
                .child(star)
                .child(action),
        )
}

/// The dialog the provider manager has open, over the whole page.
pub(super) fn render_modal(
    state: &Entity<AssistantSettingsState>,
    layout: AssistantSectionLayout,
    cx: &App,
) -> Option<AnyElement> {
    let modal = state.read(cx).modal.as_ref()?;
    let strings = &cx.global::<Settings>().active.strings;
    let close = act(state, |s, window, cx| s.close_modal(window, cx));
    let close_label = strings.text("common.close").to_owned();
    let cancel = ui::DialogButton::secondary(strings.text("common.cancel").to_owned(), {
        let close = close.clone();
        move |window, cx| close(window, cx)
    });
    let form = match &modal.kind {
        Kind::Add(form) => form,
        Kind::Remove {
            name,
            reset,
            selected,
            ..
        } => {
            let (title, body, action, kind) = if *reset {
                (
                    "assistant.resetProviderTitle",
                    "assistant.resetProviderConfirm",
                    "assistant.resetProvider",
                    ui::dialog::ButtonKind::Primary,
                )
            } else {
                (
                    "assistant.deleteProviderTitle",
                    "assistant.deleteProviderConfirm",
                    "assistant.deleteInstance",
                    ui::dialog::ButtonKind::Danger,
                )
            };
            let remove = act(state, |s, window, cx| s.remove(window, cx));
            let select = state.clone();
            return Some(
                ui::Dialog::new(&modal.focus, strings.text(title).to_owned())
                    .selected(*selected)
                    .on_select(move |index, _, cx| {
                        select.update(cx, |s, cx| {
                            if let Some(Modal {
                                kind: Kind::Remove { selected, .. },
                                ..
                            }) = &mut s.modal
                            {
                                *selected = Some(index);
                                cx.notify();
                            }
                        });
                    })
                    .on_dismiss(close_label, close)
                    .button(cancel)
                    .button(ui::DialogButton::new(
                        kind,
                        strings.text(action).to_owned(),
                        remove,
                    ))
                    .child(
                        div()
                            .whitespace_normal()
                            .child(strings.text(body).replace("{name}", name)),
                    )
                    .into_any_element(),
            );
        }
    };
    let submit = act(state, |s, _, cx| s.submit_add(cx));
    let dialog = ui::Dialog::new(
        &modal.focus,
        strings.text("assistant.addProvider").to_owned(),
    )
    .keyboard(false)
    .on_dismiss(close_label, close.clone())
    .button(cancel)
    .button(
        ui::DialogButton::primary(
            strings.text("assistant.addProvider").to_owned(),
            submit.clone(),
        )
        .disabled(state.read(cx).storing),
    )
    .child(render_add_form(state, form, layout, cx))
    .children(
        state
            .read(cx)
            .error
            .clone()
            .filter(|_| form.attempted)
            .map(|error| {
                hint(error.clone(), layout)
                    .debug_selector(|| "settings-add-error".into())
                    .id("settings-add-error")
                    .message(Voice::Alert, error)
                    .text_color(layout.theme.error)
            }),
    );
    let (focus, escape) = (modal.focus.clone(), close.clone());
    Some(
        field_keys(div(), submit, close)
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                let m = event.keystroke.modifiers;
                match event.keystroke.key.as_str() {
                    "escape" if !m.modified() => escape(window, cx),
                    "tab" if !m.control && !m.alt && !m.platform => {
                        // The page behind the dialog keeps its tab stops: skip them.
                        for _ in 0..256 {
                            if m.shift {
                                window.focus_prev(cx);
                            } else {
                                window.focus_next(cx);
                            }
                            if focus.contains_focused(window, cx) {
                                break;
                            }
                        }
                    }
                    _ => return,
                }
                cx.stop_propagation();
            })
            .absolute()
            .inset_0()
            .child(dialog)
            .into_any_element(),
    )
}

fn render_add_form(
    state: &Entity<AssistantSettingsState>,
    form: &AddForm,
    layout: AssistantSectionLayout,
    cx: &App,
) -> AnyElement {
    let theme = layout.theme;
    let scale = layout.scale;
    let active = &cx.global::<Settings>().active;
    let strings = &active.strings;
    let label = |text: &str| {
        row_title(text.to_owned(), layout).text_size(px(tokens::TEXT_SIZE_BODY * scale))
    };
    let group = || {
        div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(tokens::SPACE_6XL * scale))
    };

    let mut drivers = div()
        .id("settings-add-driver")
        .role(Role::RadioGroup)
        .aria_label(strings.text("assistant.driver").to_owned())
        .flex()
        .gap(px(tokens::SPACE_3XL * scale));
    for (index, driver) in Driver::ALL.into_iter().enumerate() {
        let selected = driver == form.driver;
        let choose = act(state, move |s, window, cx| s.set_driver(driver, window, cx));
        let step = state.clone();
        drivers = drivers.child(
            div()
                .id(("settings-add-driver", index))
                .debug_selector(move || format!("settings-add-driver-{}", driver.id()))
                .role(Role::RadioButton)
                .aria_label(driver.label())
                .aria_toggled(Toggled::from(selected))
                .track_focus(&form.drivers[index].clone().tab_stop(selected))
                .focus_visible(move |s| s.border_color(theme.primary))
                .flex()
                .flex_1()
                .items_center()
                .gap(px(tokens::SPACE_3XL * scale))
                .px(px(tokens::SPACE_9XL * scale))
                .py(px(tokens::SPACE_6XL * scale))
                .rounded(px(tokens::RADIUS_2XL))
                .border_1()
                .border_color(if selected {
                    theme.primary
                } else {
                    theme.border
                })
                .bg(theme.chrome)
                .control_states(theme.raised, selected)
                .on_click(move |_, window, cx| choose(window, cx))
                .on_key_down(move |event: &KeyDownEvent, window, cx| {
                    let count = Driver::ALL.len();
                    let next = match event.keystroke.key.as_str() {
                        "right" | "down" => (index + 1) % count,
                        "left" | "up" => (index + count - 1) % count,
                        "home" => 0,
                        "end" => count - 1,
                        _ => return,
                    };
                    cx.stop_propagation();
                    step.update(cx, |s, cx| s.set_driver(Driver::ALL[next], window, cx));
                })
                .child(provider_icon::render_provider_icon(
                    driver,
                    "",
                    None,
                    tokens::TEXT_SIZE_TITLE_MD * scale,
                    theme,
                ))
                .child(label(driver.label())),
        );
    }

    let input = |setting: Setting| {
        ui::text_field(
            form.field(setting),
            format!(
                "settings-add-{}",
                setting.id().trim_start_matches("settings-")
            ),
            setting.placeholder(form.driver),
            cx,
        )
    };
    let pick = state.clone();
    let colors = swatches(
        "settings-add-accent",
        form.accent.as_deref(),
        layout,
        move |color, _, cx| {
            pick.update(cx, |s, cx| {
                if let Some(form) = s.add_form() {
                    let same = form.accent.as_deref() == Some(color);
                    form.accent = (!same).then(|| color.to_owned());
                    cx.notify();
                }
            });
        },
    );
    let invalid = form.attempted && !AssistantSettingsState::new_id_is_valid(form, cx);
    let id_error = if invalid {
        strings.text("assistant.invalidInstanceId")
    } else {
        ""
    };
    let identity = group()
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(tokens::SPACE_SM * scale))
                .child(label(strings.text("assistant.displayName")))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(tokens::SPACE_SM * scale))
                        .pb(px(tokens::SPACE_SM * scale))
                        .children(colors),
                )
                .child(input(Setting::DisplayName)),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(tokens::SPACE_SM * scale))
                .child(label(strings.text("assistant.instanceId")))
                .child(
                    ui::text_field(&form.id, "settings-add-id", form.driver.id(), cx)
                        .invalid(invalid),
                )
                // Always laid out, so the message never moves the form.
                .child(
                    hint(id_error.to_owned(), layout)
                        .id("settings-add-id-error")
                        .message(Voice::Alert, id_error.to_owned())
                        .text_color(theme.error)
                        .min_h(px(tokens::TEXT_SIZE_KICKER
                            * tokens::LINE_HEIGHT_TEXT
                            * scale)),
                ),
        );

    let mut runtime =
        group().child(label(strings.text("assistant.runtime")).font_weight(FontWeight::NORMAL));
    for setting in Setting::ALL {
        let Some(hint_key) = setting
            .hint(form.driver)
            .filter(|_| setting.applies(form.driver))
        else {
            continue;
        };
        let mut control = div()
            .flex()
            .items_center()
            .gap(px(tokens::SPACE_XS * scale))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font_family(mono_font(cx))
                    .child(input(setting)),
            );
        if setting == Setting::LaunchArgs {
            let toggle = act(state, |s, _, cx| s.toggle_new_secret_args(cx));
            control = control.child(
                secret_toggle(
                    "settings-add-args-secret",
                    form.secret_args,
                    false,
                    layout,
                    strings,
                )
                .on_click(move |_, window, cx| toggle(window, cx)),
            );
        }
        runtime = runtime.child(
            div()
                .flex()
                .flex_col()
                .gap(px(tokens::SPACE_SM * scale))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(tokens::SPACE_9XL * scale))
                        .child(label(strings.text(setting.label(form.driver))).flex_none())
                        .child(
                            hint(strings.text(hint_key).to_owned(), layout)
                                .min_w_0()
                                .text_size(px(tokens::TEXT_SIZE_BODY * scale)),
                        ),
                )
                .child(control),
        );
    }

    div()
        .flex()
        .flex_col()
        .w_full()
        .gap(px(tokens::SPACE_10XL * scale))
        .child(hint(
            strings.text("assistant.addProviderDescription").to_owned(),
            layout,
        ))
        .child(
            group()
                .child(label(strings.text("assistant.driver")))
                .child(drivers),
        )
        .child(identity)
        .child(runtime)
        .into_any_element()
}

/// `found`: a search brought the section up, so it shows what matched.
fn render_mcp_band(
    state: &Entity<AssistantSettingsState>,
    found: bool,
    layout: AssistantSectionLayout,
    cx: &App,
) -> AnyElement {
    let active = &cx.global::<Settings>().active;
    let dark = active.dark;
    let strings = &active.strings;
    let theme = layout.theme;
    let scale = layout.scale;
    let mcp = mcp_presentation(active.agent_mcp, theme, dark, cx);
    let mono_font_name = mono_font(cx);
    let title = strings.text("settings.agentMcp").to_owned();
    let guide_focus = &state.read(cx).guide_focus;
    let open = found || state.read(cx).mcp_open;

    let (primary_label, primary_icon, primary_solid) = if mcp.needs_repair {
        (
            strings.text("settings.agentMcpRepair").to_owned(),
            "ph:arrows-clockwise",
            true,
        )
    } else if active.agent_mcp {
        (
            strings.text("settings.agentMcpDisable").to_owned(),
            "ph:warning-circle",
            false,
        )
    } else {
        (
            strings.text("settings.agentMcpEnable").to_owned(),
            "ph:check-circle",
            true,
        )
    };

    let needs_repair = mcp.needs_repair;
    // Switching off always works: also with a settings file that cannot be written, and while Codex
    // is still busy.
    let ends = active.agent_mcp && !needs_repair;
    let primary_btn = action_button(
        "settings-mcp-primary",
        ActionButtonSpec {
            debug_name: "settings-mcp-primary".into(),
            icon: primary_icon,
            label: primary_label,
            primary: primary_solid,
            disabled: if ends {
                !crate::application::update::accepting(cx)
            } else {
                !layout.editable || mcp.busy
            },
            dark,
        },
        layout,
        move |window, cx| {
            if ends {
                return runtime::end_external(cx);
            }
            if !can_edit_settings(cx) {
                return;
            }
            if !needs_repair {
                runtime::ask_external(window, cx);
            } else if cx.has_global::<Assistant>() {
                runtime::repair(window, cx);
                assistant::panel::open_guide(window, cx);
            }
        },
    );
    // What needs repair can be switched off instead.
    let disable_btn = needs_repair.then(|| {
        action_button(
            "settings-mcp-disable",
            ActionButtonSpec {
                debug_name: "settings-mcp-disable".into(),
                icon: "ph:warning-circle",
                label: strings.text("settings.agentMcpDisable").to_owned(),
                primary: false,
                disabled: !crate::application::update::accepting(cx),
                dark,
            },
            layout,
            |_, cx| runtime::end_external(cx),
        )
    });

    let opener = guide_focus.clone();
    let guide_btn = action_button(
        "settings-mcp-guide",
        ActionButtonSpec {
            debug_name: "settings-mcp-guide".into(),
            icon: "ph:info",
            label: strings.text("settings.agentMcpSetupGuide").to_owned(),
            primary: false,
            disabled: false,
            dark,
        },
        layout,
        move |window, cx| {
            if cx.has_global::<Assistant>() {
                window.focus(&opener, cx);
                assistant::panel::open_guide(window, cx);
            }
        },
    )
    .track_focus(guide_focus);

    let refresh_btn = IconButton::new(
        "settings-mcp-refresh",
        "ph:arrows-clockwise",
        strings.text("settings.agentMcpRefresh").to_owned(),
    )
    .size(px(tokens::CONTROL_HEIGHT_SM * scale))
    .icon_size(px(tokens::ICON_SIZE_SM * scale))
    .border_color(theme.border)
    .disabled(mcp.busy)
    .on_click(|_, _, cx| {
        if cx.has_global::<Assistant>() {
            runtime::refresh_guide(cx);
        }
    });

    let status_card = div()
        .id("settings-mcp-card")
        .flex()
        .when(layout.two_col, |d| {
            d.flex_row()
                .items_start()
                .justify_between()
                .gap(px(tokens::SPACE_9XL * scale))
        })
        .when(!layout.two_col, |d| {
            d.flex_col().gap(px(tokens::SPACE_6XL * scale))
        })
        .w_full()
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(tokens::SPACE_XS * scale))
                .child(
                    div()
                        .id("settings-mcp-status")
                        .message(Voice::Status, mcp.label.clone())
                        .flex()
                        .items_center()
                        .gap(px(tokens::SPACE_XL * scale))
                        .min_w_0()
                        .child(crate::ui::motion::icon(
                            mcp.icon,
                            px(tokens::ICON_SIZE_MD * scale),
                            mcp.icon_color,
                        ))
                        .child(
                            div()
                                .min_w_0()
                                .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text)
                                .whitespace_normal()
                                .child(mcp.label),
                        ),
                )
                .child(
                    div()
                        .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                        .text_color(theme.muted)
                        .whitespace_normal()
                        .child(mcp.hint),
                ),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(tokens::SPACE_MD * scale))
                .child(primary_btn)
                .children(disable_btn)
                .child(guide_btn)
                .child(refresh_btn),
        );

    let detail_row = |id: &'static str, label: String, value: String, mono: bool| {
        div()
            .id(id)
            .flex()
            .when(layout.two_col, |d| {
                d.flex_row()
                    .items_baseline()
                    .gap(px(tokens::SPACE_9XL * scale))
            })
            .when(!layout.two_col, |d| {
                d.flex_col().gap(px(tokens::SPACE_3XS * scale))
            })
            .w_full()
            .min_w_0()
            .child(
                div()
                    .when(layout.two_col, |d| d.w(relative(0.34)).flex_none())
                    .min_w_0()
                    .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                    .text_color(theme.muted)
                    .child(label),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .when(mono, |d| d.font_family(mono_font_name))
                    .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                    .text_color(theme.text)
                    .whitespace_normal()
                    .child(value),
            )
    };

    let details_dl = div()
        .id("settings-mcp-details")
        .role(Role::Group)
        .aria_label(title.clone())
        .flex()
        .flex_col()
        .gap(px(tokens::SPACE_MD * scale))
        .w_full()
        .pt(px(tokens::SPACE_6XL * scale))
        .border_t_1()
        .border_color(theme.border.opacity(0.55))
        .child(detail_row(
            "settings-mcp-detail-server",
            strings.text("settings.agentMcpServerName").to_owned(),
            mcp.server_name,
            true,
        ))
        .child(detail_row(
            "settings-mcp-detail-url",
            strings.text("settings.agentMcpUrl").to_owned(),
            mcp.server_url,
            true,
        ))
        .child(detail_row(
            "settings-mcp-detail-codex",
            strings.text("settings.agentMcpCodex").to_owned(),
            mcp.codex_location,
            !mcp.codex_missing,
        ));

    let install_callout = mcp.codex_missing.then(|| {
        div()
            .id("settings-mcp-install")
            .flex()
            .when(layout.two_col, |d| {
                d.flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(tokens::SPACE_9XL * scale))
            })
            .when(!layout.two_col, |d| {
                d.flex_col()
                    .items_start()
                    .gap(px(tokens::SPACE_6XL * scale))
            })
            .w_full()
            .pt(px(tokens::SPACE_6XL * scale))
            .border_t_1()
            .border_color(theme.border.opacity(0.55))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                    .text_color(theme.muted)
                    .whitespace_normal()
                    .child(strings.text("settings.agentMcpInstallHint").to_owned()),
            )
            .child(
                action_button(
                    "settings-mcp-install-codex",
                    ActionButtonSpec {
                        debug_name: "settings-mcp-install-codex".into(),
                        icon: "ph:arrow-square-out",
                        label: strings.text("settings.agentMcpInstallCodex").to_owned(),
                        primary: false,
                        disabled: false,
                        dark,
                    },
                    layout,
                    |_, cx| cx.open_url(codex_registration::INSTALL_URL),
                )
                .map(crate::ui::navigation_cursor),
            )
    });

    div()
        .id("settings-section-mcp")
        .flex()
        .flex_col()
        .gap(px(tokens::SPACE_9XL * scale))
        .w_full()
        .max_w(px(tokens::CONTENT_WIDTH_LG * scale))
        .py(px(tokens::SPACE_15XL * scale))
        .child(
            ui::Disclosure::new("settings-mcp-disclosure", title, open, {
                let state = state.clone();
                move |next, _, cx| {
                    state.update(cx, |state, cx| {
                        state.mcp_open = next;
                        cx.notify();
                    })
                }
            })
            .full_width(false)
            .heading_font(layout.display_font)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(tokens::SPACE_9XL * scale))
                    .w_full()
                    .child(status_card)
                    .child(details_dl)
                    .children(install_callout),
            ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        assistant::providers::EnvEntry,
        shell::catalog::{LANGUAGES, Strings},
    };
    use gpui::{Modifiers, Render, ScrollHandle, TestAppContext, VisualTestContext, size};
    use std::path::PathBuf;

    fn sample_instance(driver: Driver, id: &str, enabled: bool) -> Instance {
        Instance {
            id: id.into(),
            driver,
            display_name: format!("{} Test", driver.label()),
            accent_color: None,
            enabled,
            binary_path: Some(PathBuf::from(format!("/usr/local/bin/{}", driver.id()))),
            home_path: Some(PathBuf::from("/tmp/forbidden-account-folder")),
            shadow_home_path: None,
            launch_args: Some("--model gpt-5".into()),
            launch_args_secret: false,
            launch_args_blob: false,
            environment: vec![
                EnvEntry {
                    name: "OPENAI_BASE_URL".into(),
                    secret: false,
                    value: Some("https://api.example.test/v1".into()),
                    legacy_blob: false,
                },
                EnvEntry {
                    name: "OPENAI_API_KEY".into(),
                    secret: true,
                    value: None,
                    legacy_blob: false,
                },
            ],
            custom_models: vec![("custom/preview".into(), Some("Custom Preview".into()))],
            hidden_models: vec!["gpt-legacy".into()],
            customized: true,
        }
    }

    #[test]
    fn assistant_split_layout_switches_at_narrow_vs_wide_breakpoint() {
        assert!(!assistant_split_layout(500.0, 1.0));
        assert!(!assistant_split_layout(639.0, 1.0));
        assert!(assistant_split_layout(640.0, 1.0));
        assert!(assistant_split_layout(800.0, 1.0));
        // Breakpoint scales with UI scale.
        assert!(!assistant_split_layout(700.0, 1.25));
        assert!(assistant_split_layout(800.0, 1.25));
    }

    #[gpui::test]
    fn provider_status_maps_all_tones_accurately(cx: &mut TestAppContext) {
        let strings = Strings::default();
        let (_rig, mut cx) = setup_host(cx);
        cx.update(|_, cx| {
            let assistant = cx.global_mut::<Assistant>();
            let disabled = sample_instance(Driver::Claude, "claude", false);
            let mut codex = sample_instance(Driver::Codex, "codex", true);
            let tone = |instance: &Instance, assistant: &Assistant| {
                provider_status(instance, Some(assistant), &strings).tone
            };
            assert_eq!(tone(&disabled, assistant), ProviderTone::Disabled);
            // Not looked for yet: nothing may say that it is available.
            assistant.catalogs.remove("codex");
            assert_eq!(tone(&codex, assistant), ProviderTone::Disabled);
            let found = Catalog::Ready(Vec::new());
            assistant.catalogs.insert("codex".into(), found.clone());
            assert_eq!(tone(&codex, assistant), ProviderTone::Ready);
            let missing = Catalog::Blocked(Blocked::Missing);
            assistant.catalogs.insert("codex".into(), missing);
            assert_eq!(tone(&codex, assistant), ProviderTone::Error);
            assistant.catalogs.insert("codex".into(), Catalog::Checking);
            assert_eq!(tone(&codex, assistant), ProviderTone::Checking);
            assistant.catalogs.remove("codex");
            let headline =
                |assistant: &Assistant| provider_status(&codex, Some(assistant), &strings).headline;
            let mut signed = crate::assistant::providers::account::Status {
                version: Some("1.2.3".into()),
                auth: Auth::SignedIn(Some("ChatGPT".into())),
                email: None,
                program: None,
                home: Some("/work".into()),
                checked: Instant::now(),
            };
            assistant.statuses.insert("codex".into(), signed.clone());
            assert_eq!(headline(assistant), "Authenticated \u{b7} ChatGPT");
            signed.auth = Auth::SignedOut;
            assistant.statuses.insert("codex".into(), signed);
            assert_eq!(tone(&codex, assistant), ProviderTone::Warning);
            let status = provider_status(&codex, Some(assistant), &strings);
            assert!(
                status
                    .message
                    .unwrap()
                    .contains("CODEX_HOME set to \"/work\"")
            );
            assistant.statuses.clear();
            assistant.catalogs.insert("codex".into(), found);
            assert_eq!(refresh_label(false, None, &strings), "Refresh status");
            let now = Some(Instant::now());
            assert_eq!(refresh_label(false, now, &strings), "Checked just now");
            codex.launch_args_secret = true;
            let stored = Secret::Value("--flag".into());
            assistant.launch_args.insert("codex".into(), stored);
            assert_eq!(tone(&codex, assistant), ProviderTone::Ready);
            assistant
                .launch_args
                .insert("codex".into(), Secret::Revoked);
            assert_eq!(tone(&codex, assistant), ProviderTone::Warning);
            codex.launch_args_secret = false;
            let secret = ("KEY".into(), Secret::NeedsReauthorization);
            assistant.secrets.insert("codex".into(), vec![secret]);
            assert_eq!(tone(&codex, assistant), ProviderTone::Warning);
        });
    }

    #[test]
    fn settings_models_includes_reported_custom_and_hidden_models() {
        let instance = sample_instance(Driver::Codex, "codex", true);
        let reported = vec![
            Model {
                id: "gpt-5".into(),
                label: "GPT-5".into(),
                ..Model::default()
            },
            Model {
                id: "gpt-legacy".into(),
                label: "GPT Legacy".into(),
                ..Model::default()
            },
        ];
        let favorites = vec!["gpt-5".to_owned()];
        let merged = settings_models(&instance, &reported, &favorites);
        assert_eq!(merged.len(), 3);
        assert!(merged[0].is_favorite && !merged[0].is_hidden && !merged[0].is_custom);
        assert!(merged[1].is_hidden && !merged[1].is_custom);
        assert!(merged[2].is_custom && merged[2].label == "Custom Preview");

        let filtered = filter_models(&merged, "custom");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id, "custom/preview");
    }

    #[test]
    fn every_assistant_settings_key_exists_in_all_nine_locales() {
        let string_keys = [
            "settings.assistantPanel",
            "settings.assistantPanelDescription",
            "settings.assistantPanelToggle",
            "settings.assistantPanelStatusEnabled",
            "settings.assistantPanelStatusDisabled",
            "settings.agentMcp",
            "settings.agentMcpDescription",
            "settings.agentMcpEnable",
            "settings.agentMcpDisable",
            "settings.agentMcpRepair",
            "settings.agentMcpRefresh",
            "settings.agentMcpInstallCodex",
            "settings.agentMcpInstallHint",
            "settings.agentMcpSetupGuide",
            "settings.agentMcpStatusReady",
            "settings.agentMcpStatusReadyHint",
            "settings.agentMcpStatusDisabled",
            "settings.agentMcpStatusCodexMissing",
            "settings.agentMcpStatusMissing",
            "settings.agentMcpStatusMismatched",
            "settings.agentMcpStatusMismatchedHint",
            "settings.agentMcpStatusServerStopped",
            "settings.agentMcpStatusStarting",
            "settings.agentMcpStatusError",
            "settings.agentMcpServerName",
            "settings.agentMcpUrl",
            "settings.agentMcpCodex",
            "settings.agentMcpCodexMissing",
            "settings.agentMcpUnavailable",
            "menu.paste",
            "search.clearSearchLabel",
            "assistant.providers",
            "assistant.selectProvider",
            "assistant.refreshProviders",
            "assistant.refreshingProviders",
            "assistant.refresh",
            "assistant.status",
            "assistant.statusChecking",
            "assistant.statusNotFound",
            "assistant.statusNeedsAttention",
            "assistant.statusUnavailable",
            "assistant.statusAvailable",
            "assistant.stateReady",
            "assistant.stateDisabled",
            "assistant.stateMissing",
            "assistant.instanceMissing",
            "assistant.runtime",
            "assistant.binaryPath",
            "assistant.codexBinaryPathHint",
            "assistant.claudeBinaryPathHint",
            "assistant.piBinaryPathHint",
            "assistant.launchArgs",
            "assistant.codexLaunchArgsHint",
            "assistant.claudeLaunchArgsHint",
            "assistant.piLaunchArgsHint",
            "assistant.secretConfigured",
            "assistant.sensitiveStored",
            "assistant.plainText",
            "assistant.secret",
            "assistant.environment",
            "assistant.environmentVariables",
            "assistant.environmentDescription",
            "assistant.addEnvironment",
            "assistant.environmentName",
            "assistant.environmentValue",
            "assistant.removeEnvironment",
            "common.cancel",
            "assistant.modelsSection",
            "assistant.filterModels",
            "assistant.customModelTag",
            "assistant.hiddenModels",
            "assistant.hiddenCount",
            "assistant.noModelsFound",
            "assistant.noReportedModels",
            "assistant.effortDefault",
            "assistant.statusNotAuthenticated",
            "assistant.statusAuthenticated",
            "assistant.statusAuthenticatedWith",
            "assistant.authCustomEndpoint",
            "assistant.checkedJustNow",
            "assistant.checkedMinutesAgo",
            "assistant.checkedHoursAgo",
            "dialogs.agentAssistant.codexSignIn",
            "dialogs.agentAssistant.codexSignInHome",
            "dialogs.agentAssistant.claudeSignIn",
            "dialogs.agentAssistant.claudeSignInHome",
            "dialogs.agentAssistant.piSignIn",
            "dialogs.agentAssistant.piSignInHome",
            "assistant.addProvider",
            "assistant.addProviderDescription",
            "assistant.driver",
            "assistant.displayName",
            "assistant.instanceId",
            "assistant.invalidInstanceId",
            "assistant.enableProvider",
            "assistant.resetProvider",
            "assistant.resetProviderTooltip",
            "assistant.resetProviderTitle",
            "assistant.resetProviderConfirm",
            "assistant.deleteInstance",
            "assistant.deleteProviderTitle",
            "assistant.deleteProviderConfirm",
            "assistant.accentColor",
            "assistant.clearAccentColor",
            "assistant.codexHomePath",
            "assistant.codexHomePathHint",
            "assistant.claudeHomePath",
            "assistant.claudeHomePathHint",
            "assistant.piHomePath",
            "assistant.piHomePathHint",
            "assistant.shadowHomePath",
            "assistant.shadowHomePathHint",
            "assistant.clearLaunchArgs",
            "assistant.invalidEnvironmentName",
            "assistant.duplicateEnvironmentName",
            "assistant.enableAllModels",
            "assistant.disableAllModels",
            "assistant.addCustomModel",
            "assistant.customModelSlug",
            "assistant.customModelName",
            "assistant.addModelAction",
            "assistant.customModelRequired",
            "assistant.customModelTooLong",
            "assistant.customModelDuplicate",
            "assistant.removeCustomModel",
            "assistant.showModel",
            "assistant.hideModel",
            "assistant.allModels",
            "assistant.favorites",
            "assistant.addFavorite",
            "assistant.removeFavorite",
            "common.close",
            "dialogs.agentAssistant.unmatchedQuote",
            "dialogs.agentAssistant.shadowCodexOnly",
            "dialogs.agentAssistant.instanceNotConfigured",
            "dialogs.agentAssistant.storeUnsupported",
            "dialogs.agentAssistant.codexMissing",
            "dialogs.agentAssistant.claudeMissing",
            "dialogs.agentAssistant.piMissing",
            "dialogs.agentAssistant.secureStorageUnavailable",
            "dialogs.agentAssistant.secretNotRemoved",
            "dialogs.agentAssistant.secretUnreadable",
            "dialogs.agentAssistant.argsUnreadable",
        ];
        let plural_keys = ["assistant.modelCount", "assistant.favoriteCount"];

        for (index, (code, _)) in LANGUAGES.iter().enumerate() {
            let strings = Strings::new(index);
            for key in string_keys {
                let value = strings.text(key);
                assert!(
                    value != key && !value.trim().is_empty(),
                    "{code} missing string key {key}"
                );
            }
            for key in plural_keys {
                for n in [0, 1, 2, 5] {
                    let formatted = strings.count(key, n);
                    assert!(
                        formatted != key && formatted.contains(&n.to_string()),
                        "{code} missing plural key {key} for {n}: {formatted:?}"
                    );
                }
            }
        }
    }

    struct AssistantSettingsHost {
        state: Entity<AssistantSettingsState>,
    }

    impl Render for AssistantSettingsHost {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let active = &cx.global::<Settings>().active;
            let theme = Theme::new(active.dark);
            let scale = active.scale();
            let width = f32::from(window.viewport_size().width);
            let layout = AssistantSectionLayout {
                theme,
                scale,
                editable: true,
                main_width: width,
                two_col: width >= 544.0 * scale,
                display_font: ui::display_font(cx),
            };
            let sections = render_sections(&self.state, "", layout, cx);
            let modal = render_modal(&self.state, layout, cx);
            let page = div()
                .id("page")
                .size_full()
                .flex()
                .flex_col()
                .overflow_y_scroll()
                .track_scroll(&self.state.read(cx).page_scroll)
                .children(sections);
            div()
                .relative()
                .size_full()
                .bg(theme.chrome)
                .child(page)
                .children(modal)
                .children(assistant::panel::guide_dialog(window, cx))
        }
    }

    #[gpui::test]
    fn other_ai_apps_stay_folded_until_opened(cx: &mut TestAppContext) {
        let (rig, mut cx) = setup_host(cx);
        cx.simulate_resize(size(px(900.), px(2400.)));
        draw(&mut cx);
        assert!(cx.debug_bounds("settings-mcp-primary").is_none());
        let heading = cx.debug_bounds("settings-mcp-disclosure-trigger").unwrap();
        cx.simulate_click(heading.center(), Modifiers::none());
        draw(&mut cx);
        assert!(cx.debug_bounds("settings-mcp-primary").is_some());

        // Someone who already uses it sees it at once.
        cx.update(|window, cx| {
            Settings::set_preference(PreferenceEdit::AgentMcp(true), cx);
            let state = AssistantSettingsState::new(ScrollHandle::new(), window, cx);
            assert!(state.read(cx).mcp_open);
        });
        drop(rig);
    }

    #[gpui::test]
    fn external_mcp_guide_opens_from_settings_and_restores_focus(cx: &mut TestAppContext) {
        let (rig, mut cx) = setup_host(cx);
        rig.open_mcp(&mut cx);
        cx.simulate_resize(size(px(900.), px(1600.)));
        cx.update(|window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
        });
        let page = rig
            .state(&cx)
            .read_with(&cx, |state, _| state.page_scroll.clone());
        page.scroll_to_bottom();
        draw(&mut cx);
        let trigger = cx.debug_bounds("settings-mcp-guide").unwrap();
        cx.simulate_click(trigger.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("mcp-guide-copy-codex").is_some());

        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("mcp-guide-copy-codex").is_none());

        // Enter can reopen the guide only when focus returns to Setup guide.
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("mcp-guide-copy-codex").is_some());

        cx.simulate_click(gpui::point(px(5.), px(5.)), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("mcp-guide-copy-codex").is_none());
    }

    /// The app ends while the question is open: the next start finds no yes.
    #[gpui::test]
    fn an_open_external_mcp_question_is_no_yes_for_the_next_start(cx: &mut TestAppContext) {
        let (rig, mut cx) = setup_host(cx);
        let profile = rig.profile.path().to_owned();
        cx.update(|_, cx| cx.set_global(Settings::load(Some(&profile))));
        rig.open_mcp(&mut cx);
        cx.simulate_resize(size(px(900.), px(1600.)));
        scroll_to_end(&rig, &mut cx);
        click("settings-mcp-primary", &mut cx);
        cx.read(|cx| {
            let assistant = cx.global::<Assistant>();
            assert!(assistant.pending.is_some(), "it asks");
            assert!(assistant.external.is_none(), "nothing listens");
        });
        assert!(!Settings::load(Some(&profile)).active.agent_mcp);
    }

    const FILE: &str = r#"{
      "version": 1,
      "instances": [
        {"id": "codex", "driver": "codex", "displayName": "Codex", "enabled": true,
         "binaryPath": "/nonexistent/a/long/folder/name/for/the/codex/binary/of/this/instance/codex",
         "environment": [{"name": "OPENAI_BASE_URL", "secret": false,
                          "value": "https://a.long.host.name.example.test/with/a/long/path/that/does/not/fit/v1"}],
         "future": {"kept": true}},
        {"id": "claude", "driver": "claude", "displayName": "Claude", "enabled": false}
      ]
    }"#;

    struct Rig {
        host: Entity<AssistantSettingsHost>,
        profile: tempfile::TempDir,
    }

    impl Rig {
        fn state(&self, cx: &VisualTestContext) -> Entity<AssistantSettingsState> {
            self.host.read_with(cx, |host, _| host.state.clone())
        }

        fn open_mcp(&self, cx: &mut VisualTestContext) {
            self.state(cx).update(cx, |state, cx| {
                state.mcp_open = true;
                cx.notify();
            });
            cx.run_until_parked();
        }

        fn saved(&self) -> serde_json::Value {
            let path = crate::assistant::providers::store_path(self.profile.path());
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
        }

        fn record(&self, id: &str) -> serde_json::Value {
            let file = self.saved();
            let list = file["instances"].as_array().unwrap();
            list.iter()
                .find(|i| i["id"] == id)
                .cloned()
                .unwrap_or_default()
        }
    }

    #[cfg(unix)]
    #[gpui::test]
    fn retry_joins_discovery_and_shows_checking(cx: &mut TestAppContext) {
        use crate::assistant::providers::{Blocked, double, store_path};
        cx.executor().allow_parking();
        let (rig, mut cx) = setup_host(cx);
        let cli = rig.profile.path().join("codex");
        let calls = rig.profile.path().join("calls");
        double::script(
            &cli,
            &format!(
                "#!/bin/sh\n[ \"$1\" = --version ] && echo check >> '{}'\nexit 1\n",
                calls.display()
            ),
        );
        let mut settings: serde_json::Value = serde_json::from_str(FILE).unwrap();
        settings["instances"][0]["binaryPath"] = serde_json::json!(cli);
        std::fs::write(store_path(rig.profile.path()), settings.to_string()).unwrap();
        cx.update(|_, cx| {
            runtime::load_instances(cx);
            cx.global_mut::<Assistant>()
                .catalogs
                .insert("codex".into(), Catalog::Blocked(Blocked::Missing));
            runtime::probe_enabled(cx);
            assert!(cx.global::<Assistant>().catalogs["codex"].is_missing());
            refresh_single_provider(instances(cx)[0].clone(), cx);
            assert!(matches!(
                cx.global::<Assistant>().catalogs["codex"],
                Catalog::Checking
            ));
            refresh_all_providers(None, cx);
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while cx.read(|cx| !cx.global::<Assistant>().statuses.contains_key("codex")) {
            assert!(std::time::Instant::now() < deadline);
            cx.run_until_parked();
            std::thread::yield_now();
        }
        assert_eq!(std::fs::read_to_string(calls).unwrap(), "check\n");
    }

    fn setup_host(cx: &mut TestAppContext) -> (Rig, VisualTestContext) {
        let profile = tempfile::tempdir().unwrap();
        let path = crate::assistant::providers::store_path(profile.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, FILE).unwrap();
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::field::install(cx);
            crate::ui::install(cx);
            runtime::install_with(Some(profile.path().to_owned()), false, Vec::new(), cx);
            runtime::load_instances(cx);
            let assistant = cx.global_mut::<Assistant>();
            let model = |id: &str, label: &str| Model {
                id: id.into(),
                label: label.into(),
                ..Model::default()
            };
            assistant.catalogs.insert(
                "codex".into(),
                Catalog::Ready(vec![
                    model("gpt-5", "GPT-5"),
                    model("gpt-legacy", "GPT Legacy"),
                ]),
            );
            assistant.guide.server = "evb_viewer".into();
            assistant.guide.url = "http://127.0.0.1:38671".into();
        });
        let handle = cx.open_window(size(px(900.), px(900.)), |window, cx| {
            AssistantSettingsHost {
                state: AssistantSettingsState::new(ScrollHandle::new(), window, cx),
            }
        });
        let host = handle.entity(cx).unwrap();
        let mut visual = VisualTestContext::from_window(handle.into(), cx);
        visual.simulate_accessibility_activation();
        visual.update(|window, _| window.activate_window());
        draw(&mut visual);
        (Rig { host, profile }, visual)
    }

    fn draw(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
    }

    fn click(selector: &'static str, cx: &mut VisualTestContext) {
        draw(cx);
        let bounds = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("no {selector}"));
        cx.simulate_click(bounds.center(), Modifiers::none());
        draw(cx);
    }

    fn scroll_to_end(rig: &Rig, cx: &mut VisualTestContext) {
        let page = rig.state(cx).read_with(cx, |s, _| s.page_scroll.clone());
        page.scroll_to_bottom();
        draw(cx);
        draw(cx);
    }

    /// The accessible names of the drawn controls with a role.
    fn names(role: &str, cx: &mut VisualTestContext) -> Vec<String> {
        draw(cx);
        cx.update(|window, _| {
            crate::ui::a11y_nodes(window)
                .values()
                .filter(|node| node["aria"]["role"] == role)
                .filter_map(|node| node["aria"]["label"].as_str().map(str::to_owned))
                .collect()
        })
    }

    fn has(role: &str, name: &str, cx: &mut VisualTestContext) -> bool {
        names(role, cx).iter().any(|known| known == name)
    }

    /// Replaces the text of a clicked field and presses Enter.
    fn enter(selector: &'static str, value: &str, cx: &mut VisualTestContext) {
        click(selector, cx);
        let all = if cfg!(target_os = "macos") {
            "cmd-a"
        } else {
            "ctrl-a"
        };
        cx.simulate_keystrokes(all);
        cx.simulate_input(value);
        cx.simulate_keystrokes("enter");
        draw(cx);
    }

    #[gpui::test]
    fn unavailable_credentials_are_announced_as_an_alert(cx: &mut TestAppContext) {
        let (_rig, mut cx) = setup_host(cx);
        // Choosing the provider reads its stored secrets again.
        click("settings-provider-row-codex", &mut cx);
        let expected = cx.update(|_, cx| {
            let failure =
                crate::assistant::secrets::Failure::Unavailable("locked (synthetic)".into());
            let expected = format!(
                "{} ({failure})",
                cx.global::<Settings>()
                    .active
                    .strings
                    .text("dialogs.agentAssistant.secureStorageUnavailable"),
            );
            cx.global_mut::<Assistant>().secrets.insert(
                "codex".into(),
                vec![("KEY".into(), Secret::Unavailable(failure))],
            );
            expected
        });
        let alerts = names("Alert", &mut cx);
        assert!(alerts.contains(&expected), "{alerts:?}");
    }

    #[gpui::test]
    fn assistant_settings_renders_wide_narrow_light_and_dark_layouts(cx: &mut TestAppContext) {
        let (host, mut cx) = setup_host(cx);

        // Wide layout in light mode: rail sits beside detail pane at ASSISTANT_PROVIDER_RAIL_WIDTH.
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let rail = cx.debug_bounds("settings-assistant-rail").unwrap();
        let detail = cx.debug_bounds("settings-assistant-detail").unwrap();
        assert!(
            (f32::from(rail.size.width) - tokens::ASSISTANT_PROVIDER_RAIL_WIDTH).abs() <= 1.0,
            "rail width must match token: {rail:?}"
        );
        assert!(
            f32::from(detail.left()) >= f32::from(rail.right()) - 1.0
                && (f32::from(detail.top()) - f32::from(rail.top())).abs() <= 1.0,
            "wide layout must place detail pane beside rail: rail={rail:?} detail={detail:?}"
        );

        // Dark mode renders cleanly with identical split geometry.
        cx.update(|_, cx| Settings::set_preference(PreferenceEdit::Dark(true), cx));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let dark_rail = cx.debug_bounds("settings-assistant-rail").unwrap();
        assert_eq!(dark_rail, rail);

        // Clicking Claude row selects Claude without changing rail geometry.
        let claude_row = cx.debug_bounds("settings-provider-row-claude").unwrap();
        cx.simulate_click(claude_row.center(), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let selected = host
            .state(&cx)
            .read_with(&cx, |s, _| s.selected_instance_id.clone());
        assert_eq!(selected.as_deref(), Some("claude"));

        // Narrow layout (< 640px): rail stacks above detail pane.
        cx.simulate_resize(size(px(520.), px(1200.)));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let narrow_rail = cx.debug_bounds("settings-assistant-rail").unwrap();
        let narrow_detail = cx.debug_bounds("settings-assistant-detail").unwrap();
        assert!(
            f32::from(narrow_detail.top()) >= f32::from(narrow_rail.bottom()) - 1.0,
            "narrow layout must stack detail below rail: rail={narrow_rail:?} detail={narrow_detail:?}"
        );
    }

    #[gpui::test]
    fn assistant_settings_focus_ring_does_not_shift_control_bounds(cx: &mut TestAppContext) {
        let (rig, mut cx) = setup_host(cx);
        rig.open_mcp(&mut cx);
        let selectors = [
            "settings-assistant-refresh-all",
            "settings-provider-row-codex",
            "settings-provider-row-claude",
            "settings-provider-refresh",
            "settings-mcp-primary",
            "settings-mcp-guide",
        ];

        cx.update(|window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
        });
        let before: Vec<_> = selectors
            .iter()
            .map(|sel| (*sel, cx.debug_bounds(sel).unwrap()))
            .collect();

        for _ in 0..8 {
            cx.update(|window, cx| {
                window.focus_next(cx);
                window.refresh();
                window.draw(cx).clear(cx);
            });
            for (sel, prev) in &before {
                let next = cx.debug_bounds(sel).unwrap();
                assert!(
                    (f32::from(prev.origin.x) - f32::from(next.origin.x)).abs() <= 0.5
                        && (f32::from(prev.origin.y) - f32::from(next.origin.y)).abs() <= 0.5
                        && (f32::from(prev.size.width) - f32::from(next.size.width)).abs() <= 0.5
                        && (f32::from(prev.size.height) - f32::from(next.size.height)).abs() <= 0.5,
                    "focus shifted {sel}: before={prev:?} after={next:?}"
                );
            }
        }
    }

    #[gpui::test]
    fn the_provider_manager_offers_stables_controls_by_name(cx: &mut TestAppContext) {
        let (rig, mut cx) = setup_host(cx);
        let cx = &mut cx;
        let buttons = names("Button", cx);
        for name in [
            "Select Codex",
            "Select Claude",
            "Reset",
            "Accent color",
            "Secret",
        ] {
            assert!(buttons.iter().any(|b| b == name), "{name}: {buttons:?}");
        }
        assert_eq!(buttons.iter().filter(|b| *b == "Add provider").count(), 2);
        assert!(
            !buttons.iter().any(|b| b == "Delete"),
            "a default slot stays"
        );
        let switches = names("Switch", cx);
        for name in ["Enable Codex", "Enable Claude"] {
            assert!(switches.iter().any(|s| s == name), "{name}: {switches:?}");
        }
        let inputs = names("TextInput", cx);
        for name in [
            "Display name",
            "Binary path",
            "CODEX_HOME path",
            "Shadow home directory",
            "Launch arguments",
        ] {
            assert!(inputs.iter().any(|i| i == name), "{name}: {inputs:?}");
        }
        click("settings-provider-row-claude", cx);
        let inputs = names("TextInput", cx);
        assert!(inputs.iter().any(|i| i == "CLAUDE_CONFIG_DIR path"));
        assert!(!inputs.iter().any(|i| i == "Shadow home directory"));
        drop(rig);
    }

    #[gpui::test]
    fn edits_reach_the_file_and_keep_what_it_also_holds(cx: &mut TestAppContext) {
        let (rig, mut cx) = setup_host(cx);
        let cx = &mut cx;
        enter("settings-display-name", "Work", cx);
        assert_eq!(rig.record("codex")["displayName"], "Work");
        assert_eq!(rig.record("codex")["future"]["kept"], true);
        assert!(has("Button", "Select Work", cx));

        // A draft is saved when another provider is chosen.
        click("settings-binary-path", cx);
        cx.simulate_input("X");
        click("settings-provider-row-claude", cx);
        let binary = rig.record("codex")["binaryPath"].clone();
        assert!(binary.as_str().unwrap().contains('X'), "{binary}");

        click("settings-provider-switch-claude", cx);
        assert_eq!(rig.record("claude")["enabled"], true);
        click("settings-provider-row-codex", cx);

        click("settings-provider-accent", cx);
        click("settings-accent-swatch-5", cx);
        assert_eq!(rig.record("codex")["accentColor"], "#7c3aed");
        click("settings-provider-accent", cx);
        click("settings-provider-accent-clear", cx);
        assert!(rig.record("codex")["accentColor"].is_null());
    }

    #[gpui::test]
    fn a_provider_is_added_renamed_and_deleted_and_a_default_one_reset(cx: &mut TestAppContext) {
        let (rig, mut cx) = setup_host(cx);
        let cx = &mut cx;
        click("settings-providers-add-row", cx);
        assert!(has("Dialog", "Add provider", cx));
        assert!(names("RadioButton", cx).len() == 3);
        click("settings-add-driver-pi", cx);
        click("settings-add-display-name", cx);
        cx.simulate_input("Work Account");
        cx.simulate_keystrokes("enter");
        draw(cx);
        assert_eq!(rig.record("pi_work_account")["displayName"], "Work Account");
        assert!(has("Button", "Select Work Account", cx));
        assert!(has("TextInput", "PI_CODING_AGENT_DIR path", cx));

        click("settings-provider-remove", cx);
        assert!(has("Dialog", "Delete provider", cx));
        click("dialog-button-0", cx);
        assert!(!rig.record("pi_work_account").is_null(), "Cancel keeps it");
        click("settings-provider-remove", cx);
        click("dialog-button-1", cx);
        assert!(rig.record("pi_work_account").is_null());

        click("settings-provider-row-codex", cx);
        click("settings-provider-remove", cx);
        assert!(has("Dialog", "Reset provider", cx));
        click("dialog-button-1", cx);
        assert!(rig.record("codex").is_null());
        assert!(
            has("Button", "Select Codex", cx),
            "the default slot is back"
        );
        assert!(!has("Button", "Reset", cx));
        assert!(!rig.record("claude").is_null());
    }

    #[gpui::test]
    fn a_taken_or_malformed_id_is_refused_in_the_dialog(cx: &mut TestAppContext) {
        let (rig, mut cx) = setup_host(cx);
        let cx = &mut cx;
        let before = rig.saved();
        for id in ["codex", "Not an id"] {
            click("settings-providers-add", cx);
            enter("settings-add-id", id, cx);
            assert!(has("Dialog", "Add provider", cx), "{id}");
            cx.simulate_keystrokes("escape");
            draw(cx);
            assert!(!has("Dialog", "Add provider", cx));
        }
        assert_eq!(rig.saved(), before);
    }

    #[gpui::test]
    fn a_provider_that_was_not_added_keeps_its_form(cx: &mut TestAppContext) {
        let (rig, mut cx) = setup_host(cx);
        let cx = &mut cx;
        let before = rig.saved();
        let state = rig.state(cx);
        click("settings-providers-add", cx);
        click("settings-add-display-name", cx);
        cx.simulate_input("Work Account");
        // The credential service of the tests refuses the secret arguments.
        state.update(cx, |s, cx| {
            s.toggle_new_secret_args(cx);
            let form = s.add_form().unwrap();
            let field = form.field(Setting::LaunchArgs).clone();
            field.update(cx, |f, cx| f.sync_text("--synthetic", false, None, cx));
        });
        cx.simulate_keystrokes("enter");
        draw(cx);
        assert_eq!(rig.saved(), before);
        assert!(has("Dialog", "Add provider", cx));
        assert!(cx.debug_bounds("settings-add-error").is_some());
        // Without the secret the same form is saved.
        state.update(cx, |s, cx| s.toggle_new_secret_args(cx));
        cx.simulate_keystrokes("enter");
        draw(cx);
        assert!(!has("Dialog", "Add provider", cx));
        assert_eq!(
            rig.record("codex_work_account")["displayName"],
            "Work Account"
        );
    }

    #[gpui::test]
    fn models_are_hidden_shown_added_and_removed(cx: &mut TestAppContext) {
        let (rig, mut cx) = setup_host(cx);
        let cx = &mut cx;
        // The catalog of a provider that is not installed is not read again.
        scroll_to_end(&rig, cx);
        click("settings-models-toggle-all", cx);
        assert_eq!(
            rig.record("codex")["hiddenModels"],
            serde_json::json!(["gpt-5", "gpt-legacy"])
        );
        assert!(has("Button", "Show in picker: GPT-5", cx));
        scroll_to_end(&rig, cx);
        click("settings-models-toggle-all", cx);
        assert!(rig.record("codex")["hiddenModels"].is_null());
        assert!(has("Button", "Hide from picker: GPT-5", cx));

        scroll_to_end(&rig, cx);
        click("settings-models-add", cx);
        scroll_to_end(&rig, cx);
        enter("settings-model-slug", "gpt-5", cx);
        let error = rig.state(cx).read_with(cx, |s, _| s.model_error);
        assert_eq!(error, Some("assistant.customModelDuplicate"));
        assert!(rig.record("codex")["customModels"].is_null());
        scroll_to_end(&rig, cx);
        enter("settings-model-slug", "gpt-6-custom", cx);
        assert_eq!(
            rig.record("codex")["customModels"],
            serde_json::json!([{"slug": "gpt-6-custom"}])
        );
        assert!(has("Button", "Remove custom model: gpt-6-custom", cx));
        let state = rig.state(cx);
        state.update(cx, |s, cx| s.remove_model("gpt-6-custom", cx));
        assert!(rig.record("codex")["customModels"].is_null());
    }

    #[gpui::test]
    fn the_list_stays_in_view_beside_a_long_form(cx: &mut TestAppContext) {
        let (rig, mut cx) = setup_host(cx);
        let cx = &mut cx;
        // A low window with the section below unfolded leaves room to scroll.
        cx.simulate_resize(size(px(900.), px(600.)));
        rig.open_mcp(cx);
        draw(cx);
        let before = cx.debug_bounds("settings-provider-row-codex").unwrap();
        let page = rig.state(cx).read_with(cx, |s, _| s.page_scroll.clone());
        page.set_offset(gpui::point(px(0.), px(-500.)));
        draw(cx);
        let after = cx.debug_bounds("settings-provider-row-codex").unwrap();
        let detail = cx.debug_bounds("settings-assistant-detail").unwrap();
        assert!(before.top() > px(100.) && detail.top() < px(-100.));
        assert!(after.top() >= px(0.) && after.top() < px(4.), "{after:?}");
        // Another provider is shown from its first field.
        click("settings-provider-row-claude", cx);
        let detail = cx.debug_bounds("settings-assistant-detail").unwrap();
        assert!(detail.top().abs() < px(4.), "{detail:?}");
    }

    #[gpui::test]
    fn a_variable_row_keeps_its_buttons_beside_a_long_value(cx: &mut TestAppContext) {
        let (rig, mut cx) = setup_host(cx);
        let cx = &mut cx;
        let copy = cx.debug_bounds("settings-binary-path-copy").unwrap();
        assert!(f32::from(copy.size.width) >= 160.0, "{copy:?}");
        scroll_to_end(&rig, cx);
        let pane = cx.debug_bounds("settings-assistant-detail").unwrap();
        let value = cx.debug_bounds("settings-env-value-0").unwrap();
        for button in ["settings-env-secret-0", "settings-env-remove-0"] {
            let bounds = cx.debug_bounds(button).unwrap();
            assert!(
                bounds.left() >= value.right() && bounds.right() <= pane.right(),
                "{button}: {bounds:?} {value:?} {pane:?}"
            );
            assert!((bounds.center().y - value.center().y).abs() < px(2.));
        }

        click("settings-env-add", cx);
        scroll_to_end(&rig, cx);
        enter("settings-env-name-1", "1BAD", cx);
        let error = rig
            .state(cx)
            .read_with(cx, |s, _| s.environment_error.clone());
        assert!(error.is_some_and(|e| e.contains("1BAD")));
        assert_eq!(
            rig.record("codex")["environment"].as_array().unwrap().len(),
            1
        );
        enter("settings-env-name-1", "SECOND", cx);
        assert_eq!(rig.record("codex")["environment"][1]["name"], "SECOND");
        scroll_to_end(&rig, cx);
        click("settings-env-remove-0", cx);
        assert_eq!(rig.record("codex")["environment"][0]["name"], "SECOND");
    }

    /// Two open Settings pages: each saves its own changes to the variables and
    /// keeps what the other saved meanwhile.
    #[gpui::test]
    fn two_settings_pages_keep_each_others_variables(cx: &mut TestAppContext) {
        use crate::assistant::{
            providers::store,
            secrets::{Store, double::Memory},
        };
        let (rig, mut cx) = setup_host(cx);
        let cx = &mut cx;
        let first = rig.state(cx);
        let second =
            cx.update(|window, cx| AssistantSettingsState::new(ScrollHandle::new(), window, cx));
        // Edits the variable of that name, or the new row.
        let write = |page: &Entity<AssistantSettingsState>,
                     name: &str,
                     value: &str,
                     cx: &mut VisualTestContext| {
            page.update(cx, |s, cx| {
                let rows = &s.detail.as_ref().unwrap().rows;
                let known = rows.iter().find(|r| r.name.read(cx).text() == name);
                let row = known.or(rows.last()).unwrap();
                for (field, text) in [(&row.name, name), (&row.value, value)] {
                    field.update(cx, |f, cx| f.sync_text(text, false, None, cx));
                }
            });
        };
        let commit = |page: &Entity<AssistantSettingsState>, cx: &mut VisualTestContext| {
            page.update_in(cx, |s, window, cx| s.commit_environment(window, cx));
            draw(cx);
        };
        let value = |rig: &Rig, name: &str| -> Option<String> {
            let record = rig.record("codex");
            let list = record["environment"].as_array().unwrap();
            let entry = list.iter().find(|e| e["name"] == name)?;
            Some(entry["value"].as_str().unwrap_or("(secret)").to_owned())
        };

        // The second page has an empty new row when the first one saves a secret.
        second.update_in(cx, |s, window, cx| s.add_variable(window, cx));
        let secrets = Store::open(rig.profile.path(), Box::new(Memory::new()));
        let secret = vec![(store::env_field("KEY"), "synthetic".to_owned())];
        store::whole::edit(rig.profile.path(), &secrets, "codex", &secret, |i| {
            i.environment.push(EnvEntry {
                name: "KEY".into(),
                secret: true,
                value: None,
                legacy_blob: false,
            });
        })
        .unwrap();
        cx.update(|_, cx| runtime::load_instances(cx));
        draw(cx);
        let kept = |rig: &Rig| {
            assert_eq!(value(rig, "KEY").as_deref(), Some("(secret)"));
            let secret = secrets.get("codex", &store::env_field("KEY"), false);
            assert!(matches!(secret, Secret::Value(_)), "the secret is gone");
        };
        commit(&second, cx);
        kept(&rig);
        // Its own row is then saved beside the secret.
        write(&second, "SECOND", "2", cx);
        commit(&second, cx);
        kept(&rig);
        assert_eq!(value(&rig, "SECOND").as_deref(), Some("2"));

        // Different variables: both changes stay. The same one: the last wins.
        second.update_in(cx, |s, window, cx| s.add_variable(window, cx));
        write(&second, "OPENAI_BASE_URL", "from second", cx);
        write(&first, "SECOND", "from first", cx);
        commit(&first, cx);
        commit(&second, cx);
        kept(&rig);
        assert_eq!(
            value(&rig, "OPENAI_BASE_URL").as_deref(),
            Some("from second")
        );
        assert_eq!(value(&rig, "SECOND").as_deref(), Some("from first"));
        write(&second, "SECOND", "last", cx);
        commit(&second, cx);
        assert_eq!(value(&rig, "SECOND").as_deref(), Some("last"));

        // A variable removed on one page does not come back from the other.
        second.update_in(cx, |s, window, cx| s.add_variable(window, cx));
        first.update_in(cx, |s, window, cx| {
            let rows = &s.detail.as_ref().unwrap().rows;
            let row = rows.iter().find(|r| r.name.read(cx).text() == "SECOND");
            let id = row.unwrap().id;
            s.remove_variable(id, window, cx);
        });
        draw(cx);
        write(&second, "THIRD", "3", cx);
        commit(&second, cx);
        kept(&rig);
        assert_eq!(value(&rig, "SECOND"), None);
        assert_eq!(value(&rig, "THIRD").as_deref(), Some("3"));
    }

    /// The lock of a provider that is off, so that nothing but Settings reads its secrets.
    #[gpui::test]
    fn the_lock_keeps_secret_launch_arguments_it_does_not_know(cx: &mut TestAppContext) {
        use crate::assistant::{
            providers::store,
            secrets::{Store, double::Memory},
        };
        let (rig, mut cx) = setup_host(cx);
        let cx = &mut cx;
        let secrets = Store::open(rig.profile.path(), Box::new(Memory::new()));
        let secret = vec![(store::LAUNCH_ARGS.to_owned(), "--synthetic".to_owned())];
        store::whole::edit(rig.profile.path(), &secrets, "codex", &secret, |i| {
            i.enabled = false;
            i.launch_args_secret = true;
        })
        .unwrap();
        cx.update(|_, cx| runtime::load_instances(cx));
        draw(cx);
        let state = rig.state(cx);
        let toggle = |cx: &mut VisualTestContext| {
            state.update(cx, |s, cx| s.toggle_secret_args(cx));
            draw(cx);
        };
        let shown =
            |cx: &mut VisualTestContext| cx.update(|_, cx| args_configured(&instances(cx)[0], cx));
        let forget = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                let assistant = cx.global_mut::<Assistant>();
                assistant.launch_args.clear();
                // As after a start with every provider off: the panel reads none.
                assistant.selected = None;
            });
        };
        let kept = |rig: &Rig| {
            assert_eq!(rig.record("codex")["launchArgsSecret"], true);
            let secret = secrets.get("codex", store::LAUNCH_ARGS, false);
            assert!(matches!(secret, Secret::Value(_)), "the secret is gone");
        };
        forget(cx);
        assert!(!shown(cx), "not read yet");
        toggle(cx);
        kept(&rig);

        let codex = cx.update(|_, cx| instances(cx)[0].clone());
        let reads: [&dyn Fn(&mut App); 3] = [
            &prepare_on_open,
            &|cx| refresh_single_provider(codex.clone(), cx),
            &|cx| refresh_all_providers(None, cx),
        ];
        for (case, read) in reads.into_iter().enumerate() {
            forget(cx);
            cx.update(|_, cx| read(cx));
            draw(cx);
            assert!(shown(cx), "case {case}");
            toggle(cx);
            kept(&rig);
        }

        // Known to have no value: the lock opens it.
        secrets.revoke("codex", store::LAUNCH_ARGS).unwrap();
        cx.update(|_, cx| prepare_on_open(cx));
        draw(cx);
        toggle(cx);
        assert!(rig.record("codex")["launchArgsSecret"].is_null());
    }

    #[gpui::test]
    fn refused_secret_launch_arguments_show_an_error_at_the_field(cx: &mut TestAppContext) {
        let (rig, mut cx) = setup_host(cx);
        let cx = &mut cx;
        let before = rig.saved();
        let field = cx.debug_bounds("settings-launch-args").unwrap();
        let page = rig.state(cx).read_with(cx, |s, _| s.page_scroll.clone());
        page.set_offset(gpui::point(px(0.), px(400.) - field.top()));
        draw(cx);
        let value = cx.debug_bounds("settings-launch-args-value").unwrap();
        cx.simulate_click(
            gpui::point(value.right() - px(12.), value.center().y),
            Modifiers::none(),
        );
        enter("settings-launch-args", "--model example", cx);

        let field = cx.debug_bounds("settings-launch-args").unwrap();
        let error = cx.debug_bounds("settings-launch-args-error").unwrap();
        assert_eq!(error.left(), field.left());
        assert!(error.top() >= field.bottom() && error.top() - field.bottom() < px(12.));
        assert!(
            cx.debug_bounds("settings-assistant-instances-error")
                .is_none()
        );
        assert_eq!(rig.saved(), before);
    }

    #[gpui::test]
    fn a_newer_file_is_shown_as_an_error_and_not_changed(cx: &mut TestAppContext) {
        let (rig, mut cx) = setup_host(cx);
        let cx = &mut cx;
        let path = crate::assistant::providers::store_path(rig.profile.path());
        std::fs::write(&path, r#"{"version": 2, "instances": []}"#).unwrap();
        enter("settings-display-name", "Work", cx);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            r#"{"version": 2, "instances": []}"#
        );
        let state = rig.state(cx);
        assert!(state.read_with(cx, |s, _| s.error.is_some()));
    }
}
