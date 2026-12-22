//! Assistant panel, provider manager, and External MCP sections of the Settings page,
//! matching Stable's `SettingsAgentPanel.vue` and `SettingsAgentInstanceCard.vue`.
//!
//! Provider configurations come read-only from `assistant::runtime` (Track A owns
//! `providers.json` writes and per-account home folders). Secret environment variables
//! store and revoke through the existing `runtime::store_secret` / `runtime::revoke_secret`
//! credential service APIs.
use super::{can_edit_settings, matches_query, text};
use crate::{
    assistant::{
        self,
        codex_registration::{self, State as Registration},
        models::Model,
        providers::{Driver, EnvEntry, Instance},
        runtime::{self, Assistant, Catalog},
        secrets::Secret,
    },
    field::Field,
    shell::{
        catalog::Strings,
        settings::{PreferenceEdit, Settings},
        theme::{KeyboardControl, Theme},
    },
    ui::{
        self, Badge, BadgeSize, BadgeTone, BadgeVariant, CaretSide, Disclosure, IconButton, Switch,
        SwitchSize, TooltipExt as _, mono_font, tokens,
    },
};
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, FocusHandle, FontWeight, Hsla, KeyDownEvent,
    MouseButton, Role, ScrollHandle, SharedString, Subscription, Toggled, Window, div, point,
    prelude::*, px, relative, rgba, svg,
};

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

/// Bounded height for the side-by-side Providers split pane so the left provider
/// rail stays pinned while the right detail pane scrolls Runtime/Environment/Models.
const PROVIDER_SPLIT_HEIGHT: f32 = 580.0;

/// Draft row created by clicking `+ Add variable` in a provider's Environment section.
pub(super) struct EnvDraft {
    pub(super) instance_id: String,
    pub(super) name: Entity<Field>,
    pub(super) value: Entity<Field>,
    pub(super) secret: bool,
}

/// UI state owned by `SettingsPage` for the Assistant provider split-pane manager.
pub(super) struct AssistantSettingsState {
    pub(super) selected_instance_id: Option<String>,
    pub(super) models_expanded: bool,
    pub(super) model_filter: Entity<ui::SearchField>,
    /// Last credential-store or env validation error shown in the reserved alert slot.
    pub(super) secret_feedback: Option<(String, String)>,
    /// Active `+ Add variable` inline draft row, if open for the selected instance.
    pub(super) env_draft: Option<EnvDraft>,
    pub(super) rail_scroll: ScrollHandle,
    pub(super) detail_scroll: ScrollHandle,
    guide_focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl AssistantSettingsState {
    pub(super) fn new(cx: &mut App) -> Entity<Self> {
        let filter_label = text(cx, "assistant.filterModels");
        let model_filter = ui::SearchField::new("", filter_label, cx);
        cx.new(|cx| {
            let sub = cx.subscribe(&model_filter, |_, _, _: &ui::SearchChanged, cx| {
                cx.notify();
            });
            Self {
                selected_instance_id: None,
                models_expanded: true,
                model_filter,
                secret_feedback: None,
                env_draft: None,
                rail_scroll: ScrollHandle::new(),
                detail_scroll: ScrollHandle::new(),
                guide_focus: cx.focus_handle(),
                _subscriptions: vec![sub],
            }
        })
    }

    pub(super) fn select_instance(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_instance_id.as_deref() == Some(id.as_str()) {
            return;
        }
        self.selected_instance_id = Some(id.clone());
        self.secret_feedback = None;
        self.env_draft = None;
        self.detail_scroll.set_offset(point(px(0.), px(0.)));
        self.model_filter
            .update(cx, |field, cx| field.set_text("", window, cx));
        if cx.has_global::<Assistant>() {
            let has_secrets = cx
                .global::<Assistant>()
                .instances
                .as_ref()
                .and_then(|list| list.iter().find(|inst| inst.id == id))
                .is_some_and(|inst| inst.environment.iter().any(|entry| entry.secret));
            if has_secrets {
                runtime::refresh_secrets(&id, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn begin_add_env(&mut self, instance_id: String, cx: &mut Context<Self>) {
        let name_label = text(cx, "assistant.environmentName");
        let value_label = text(cx, "assistant.environmentValue");
        let name = cx.new(|cx| Field::inline_search("", name_label, cx));
        let value = cx.new(|cx| Field::inline_search("", value_label, cx));
        self.secret_feedback = None;
        self.env_draft = Some(EnvDraft {
            instance_id,
            name,
            value,
            secret: false,
        });
        cx.notify();
    }
}

/// Loads configured provider instances and External MCP status once when Settings opens.
pub(super) fn prepare_on_open(cx: &mut App) {
    if !cx.has_global::<Assistant>() {
        return;
    }
    runtime::load_instances(cx);
    runtime::refresh_guide(cx);
    let first_with_secrets = cx
        .global::<Assistant>()
        .instances
        .as_ref()
        .and_then(|list| list.first())
        .filter(|inst| inst.environment.iter().any(|entry| entry.secret))
        .map(|inst| inst.id.clone());
    if let Some(id) = first_with_secrets {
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

/// Pure presentation row for the Runtime section. Never includes per-account folder paths
/// (`homePath`, `shadowHomePath`, `CODEX_HOME`, `CLAUDE_CONFIG_DIR`, `PI_CODING_AGENT_DIR`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RuntimeRow {
    pub(super) id: &'static str,
    pub(super) label: String,
    pub(super) hint: String,
    pub(super) value: String,
    pub(super) is_default: bool,
    pub(super) is_secret: bool,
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

fn instance_display_name(instance: &Instance) -> String {
    let trimmed = instance.display_name.trim();
    if trimmed.is_empty() {
        instance.driver.label().to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn driver_missing_message_key(driver: Driver) -> &'static str {
    match driver {
        Driver::Codex => "dialogs.agentAssistant.codexMissing",
        Driver::Claude => "dialogs.agentAssistant.claudeMissing",
        Driver::Pi => "dialogs.agentAssistant.piMissing",
    }
}

fn driver_binary_hint_key(driver: Driver) -> &'static str {
    match driver {
        Driver::Codex => "assistant.codexBinaryPathHint",
        Driver::Claude => "assistant.claudeBinaryPathHint",
        Driver::Pi => "assistant.piBinaryPathHint",
    }
}

fn driver_launch_args_hint_key(driver: Driver) -> &'static str {
    match driver {
        Driver::Codex => "assistant.codexLaunchArgsHint",
        Driver::Claude => "assistant.claudeLaunchArgsHint",
        Driver::Pi => "assistant.piLaunchArgsHint",
    }
}

pub(super) fn provider_status(
    instance: &Instance,
    catalog: Option<&Catalog>,
    secrets: Option<&[(String, Secret)]>,
    strings: &Strings,
) -> ProviderStatus {
    let display_name = instance_display_name(instance);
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
    if instance.launch_args_secret {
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
    if let Some(Catalog::Failed(why)) = catalog {
        if why == "Missing" {
            return ProviderStatus {
                tone: ProviderTone::Error,
                headline: strings.text("assistant.statusNotFound").to_owned(),
                message: Some(
                    strings
                        .text(driver_missing_message_key(instance.driver))
                        .to_owned(),
                ),
            };
        }
        if why == "Disabled" {
            return ProviderStatus {
                tone: ProviderTone::Disabled,
                headline: strings.text("assistant.stateDisabled").to_owned(),
                message: None,
            };
        }
        return ProviderStatus {
            tone: ProviderTone::Error,
            headline: strings.text("assistant.statusUnavailable").to_owned(),
            message: Some(why.clone()),
        };
    }
    ProviderStatus {
        tone: ProviderTone::Ready,
        headline: strings.text("assistant.statusAvailable").to_owned(),
        message: None,
    }
}

/// Builds the Runtime summary rows for a provider instance.
///
/// Per-account folder fields (`homePath`, `shadowHomePath`, `codexHomePath`,
/// `claudeHomePath`, `piHomePath`) are intentionally excluded until Track A
/// completes folder isolation support.
pub(super) fn runtime_summary_rows(instance: &Instance, strings: &Strings) -> Vec<RuntimeRow> {
    let binary_value = instance
        .binary_path
        .as_ref()
        .map(|path| path.to_string_lossy().into_owned());
    let binary_is_default = binary_value.is_none();
    let binary_row = RuntimeRow {
        id: "binary-path",
        label: strings.text("assistant.binaryPath").to_owned(),
        hint: strings
            .text(driver_binary_hint_key(instance.driver))
            .to_owned(),
        value: binary_value.unwrap_or_else(|| instance.driver.id().to_owned()),
        is_default: binary_is_default,
        is_secret: false,
    };

    let (args_value, args_is_default, args_hint) = if instance.launch_args_secret {
        (
            strings.text("assistant.secretConfigured").to_owned(),
            false,
            strings.text("assistant.sensitiveStored").to_owned(),
        )
    } else if let Some(args) = instance
        .launch_args
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        (
            args.to_owned(),
            false,
            strings
                .text(driver_launch_args_hint_key(instance.driver))
                .to_owned(),
        )
    } else {
        (
            strings.text("assistant.effortDefault").to_owned(),
            true,
            strings
                .text(driver_launch_args_hint_key(instance.driver))
                .to_owned(),
        )
    };

    let args_row = RuntimeRow {
        id: "launch-args",
        label: strings.text("assistant.launchArgs").to_owned(),
        hint: args_hint,
        value: args_value,
        is_default: args_is_default,
        is_secret: instance.launch_args_secret,
    };

    vec![binary_row, args_row]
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

    for hidden_id in &instance.hidden_models {
        if !items.iter().any(|item| &item.id == hidden_id) {
            let is_favorite = favorites.iter().any(|fav| fav == hidden_id);
            items.push(SettingsModelItem {
                id: hidden_id.clone(),
                label: hidden_id.clone(),
                is_custom: false,
                is_hidden: true,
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
    let palette = if dark { tokens::DARK } else { tokens::LIGHT };
    match tone {
        ProviderTone::Ready => theme.success,
        ProviderTone::Warning => rgba(palette.warning).into(),
        ProviderTone::Error => theme.error,
        ProviderTone::Checking | ProviderTone::Disabled => theme.muted,
    }
}

fn refresh_single_provider(instance: Instance, cx: &mut App) {
    if !cx.has_global::<Assistant>() {
        return;
    }
    runtime::load_instances(cx);
    if instance.environment.iter().any(|entry| entry.secret) {
        runtime::refresh_secrets(&instance.id, cx);
    }
    if instance.enabled {
        {
            let assistant = cx.global_mut::<Assistant>();
            if !matches!(
                assistant.catalogs.get(&instance.id),
                Some(Catalog::Checking)
            ) {
                assistant.catalogs.remove(&instance.id);
            }
        }
        runtime::probe(&instance, cx);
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
    if let Some(id) = selected_id.or_else(|| instances.first().map(|inst| inst.id.clone()))
        && instances
            .iter()
            .any(|inst| inst.id == id && inst.environment.iter().any(|entry| entry.secret))
    {
        runtime::refresh_secrets(&id, cx);
    }
    for instance in instances {
        if !instance.enabled {
            continue;
        }
        {
            let assistant = cx.global_mut::<Assistant>();
            if !matches!(
                assistant.catalogs.get(&instance.id),
                Some(Catalog::Checking)
            ) {
                assistant.catalogs.remove(&instance.id);
            }
        }
        runtime::probe(&instance, cx);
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
    let palette = if dark { tokens::DARK } else { tokens::LIGHT };
    let warning_color: Hsla = rgba(palette.warning).into();
    let assistant = cx.try_global::<Assistant>();
    let running = assistant.is_some_and(|a| a.external.is_some());
    let guide = assistant.map(|a| &a.guide);
    let busy = guide.is_some_and(|g| g.busy);
    let error = guide.and_then(|g| g.error.clone());
    let codex = guide.and_then(|g| g.codex.clone());
    let registration = guide.and_then(|g| g.registration.clone());
    let codex_installed = codex.is_some();

    let kind = if busy {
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
        McpStatusKind::Starting => ("ph:circle-notch", theme.dimmed),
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
        "assistant.refreshProviders",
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
            haystacks.push(instance_display_name(instance));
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
    let palette = if spec.dark {
        tokens::DARK
    } else {
        tokens::LIGHT
    };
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
            .cursor_pointer()
            .hover(move |s| {
                if primary {
                    s.bg(primary_hover).border_color(primary_hover)
                } else {
                    s.bg(theme.hover)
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

/// Renders a compact (xs) fixed-border outline button with a leading icon.
fn compact_button(
    id: impl Into<gpui::ElementId>,
    debug_name: String,
    icon: &'static str,
    label: String,
    disabled: bool,
    layout: AssistantSectionLayout,
    on_activate: impl Fn(&mut Window, &mut App) + Clone + 'static,
) -> AnyElement {
    let theme = layout.theme;
    let scale = layout.scale;
    let mut btn = div()
        .id(id)
        .debug_selector(move || debug_name.clone())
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
        .border_color(theme.border)
        .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.text)
        .child(
            svg()
                .path(icon)
                .size(px(tokens::ICON_SIZE_XS * scale))
                .flex_none()
                .text_color(theme.muted),
        )
        .child(div().whitespace_nowrap().child(label));

    if disabled {
        btn = btn
            .opacity(tokens::OPACITY_DISABLED)
            .a11y_synthetic_children(|tree| tree.parent_node().set_disabled());
    } else {
        let key_act = on_activate.clone();
        btn = btn
            .keyboard_control(theme)
            .cursor_pointer()
            .hover(move |s| s.bg(theme.hover))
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
    btn.into_any_element()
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
        sections.push(render_mcp_band(&state.read(cx).guide_focus, layout, cx));
    }
    sections
}

fn render_assistant_band(
    state: &Entity<AssistantSettingsState>,
    layout: AssistantSectionLayout,
    cx: &App,
) -> AnyElement {
    let active = &cx.global::<Settings>().active;
    let dark = active.dark;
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
                        }
                    }),
            ),
        );

    let assistant = cx.try_global::<Assistant>();
    let instances: Vec<Instance> = assistant
        .and_then(|a| a.instances.clone())
        .unwrap_or_default();
    let instances_error = assistant.and_then(|a| a.instances_error.clone());
    let any_checking = assistant.is_some_and(|a| {
        a.catalogs
            .values()
            .any(|catalog| matches!(catalog, Catalog::Checking))
    });

    let selected_id = {
        let wanted = state.read(cx).selected_instance_id.as_deref();
        wanted
            .filter(|id| instances.iter().any(|inst| inst.id == *id))
            .map(str::to_owned)
            .or_else(|| instances.first().map(|inst| inst.id.clone()))
    };
    let selected_for_refresh = selected_id.clone();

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
                .id("settings-assistant-providers-heading")
                .role(Role::Heading)
                .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text)
                .child(strings.text("assistant.providers").to_owned()),
        )
        .child(compact_button(
            "settings-assistant-refresh-all",
            "settings-assistant-refresh-all".into(),
            if any_checking {
                "ph:circle-notch"
            } else {
                "ph:arrows-clockwise"
            },
            strings
                .text(if any_checking {
                    "assistant.refreshingProviders"
                } else {
                    "assistant.refreshProviders"
                })
                .to_owned(),
            any_checking,
            layout,
            move |_, cx| refresh_all_providers(selected_for_refresh.clone(), cx),
        ));

    let error_banner = instances_error.map(|error| {
        div()
            .id("settings-assistant-instances-error")
            .role(Role::Alert)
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

    if instances.is_empty() {
        rail_content = rail_content.child(
            div()
                .px(px(tokens::SPACE_9XL * scale))
                .py(px(tokens::SPACE_9XL * scale))
                .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                .text_color(theme.muted)
                .whitespace_normal()
                .child(strings.text("assistant.instanceMissing").to_owned()),
        );
    } else {
        for (idx, instance) in instances.iter().enumerate() {
            let is_selected = selected_id.as_deref() == Some(instance.id.as_str());
            let display_name = instance_display_name(instance);
            let catalog = assistant.and_then(|a| a.catalogs.get(&instance.id));
            let secrets = assistant
                .and_then(|a| a.secrets.get(&instance.id))
                .map(Vec::as_slice);
            let status = provider_status(instance, catalog, secrets, strings);
            let dot_color = tone_dot_color(status.tone, theme, dark);
            let row_id = instance.id.clone();
            let row_debug = format!("settings-provider-row-{}", instance.id);
            let state_handle = state.clone();
            let select_aria = strings
                .text("assistant.selectProvider")
                .replace("{name}", &display_name);
            let enabled_badge = Badge::new(
                strings
                    .text(if instance.enabled {
                        "assistant.stateReady"
                    } else {
                        "assistant.stateDisabled"
                    })
                    .to_owned(),
            )
            .tone(if instance.enabled {
                BadgeTone::Success
            } else {
                BadgeTone::Neutral
            })
            .variant(if instance.enabled {
                BadgeVariant::Soft
            } else {
                BadgeVariant::Outline
            })
            .size(BadgeSize::Xs);

            let select_action = move |window: &mut Window, cx: &mut App| {
                state_handle.update(cx, |s, cx| {
                    s.select_instance(row_id.clone(), window, cx);
                });
            };
            let key_select = select_action.clone();

            rail_content = rail_content.child(
                div()
                    .id(("settings-provider-row", idx))
                    .debug_selector(move || row_debug.clone())
                    .role(Role::Button)
                    .aria_label(SharedString::from(select_aria))
                    .aria_toggled(if is_selected {
                        Toggled::True
                    } else {
                        Toggled::False
                    })
                    .keyboard_control(theme)
                    .flex()
                    .items_center()
                    .gap(px(tokens::SPACE_6XL * scale))
                    .w_full()
                    .min_w_0()
                    .px(px(tokens::SPACE_9XL * scale))
                    .py(px(tokens::SPACE_6XL * scale))
                    .border_b_1()
                    .border_color(theme.border.opacity(0.55))
                    .bg(if is_selected {
                        theme.selected
                    } else {
                        gpui::transparent_black()
                    })
                    .when(!is_selected, |d| d.hover(move |s| s.bg(theme.hover)))
                    .when(!instance.enabled && !is_selected, |d| {
                        d.opacity(tokens::OPACITY_MUTED)
                    })
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(move |_: &ClickEvent, window, cx| select_action(window, cx))
                    .on_key_down(move |event: &KeyDownEvent, window, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space")
                            && !event.keystroke.modifiers.modified()
                        {
                            key_select(window, cx);
                            cx.stop_propagation();
                        }
                    })
                    .child(assistant::panel::provider_icon::render_provider_icon(
                        instance.driver,
                        &assistant::panel::provider_icon::instance_badge(instance, &instances),
                        tokens::ICON_SIZE_MD * scale,
                        theme,
                    ))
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
                                    .items_center()
                                    .gap(px(tokens::SPACE_SM * scale))
                                    .min_w_0()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .flex_1()
                                            .truncate()
                                            .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.text)
                                            .child(display_name),
                                    )
                                    .child(
                                        Badge::new(instance.driver.label())
                                            .tone(BadgeTone::Neutral)
                                            .variant(BadgeVariant::Soft)
                                            .size(BadgeSize::Xs),
                                    ),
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
                                            .bg(dot_color),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .flex_1()
                                            .truncate()
                                            .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                                            .text_color(theme.muted)
                                            .child(status.headline),
                                    ),
                            ),
                    )
                    .child(enabled_badge),
            );
        }
    }

    let selected_instance = selected_id
        .as_deref()
        .and_then(|id| instances.iter().find(|inst| inst.id == id));
    let detail_width = if split {
        (layout.main_width - tokens::ASSISTANT_PROVIDER_RAIL_WIDTH * scale).max(0.0)
    } else {
        layout.main_width
    };
    let detail_inner = render_provider_detail(
        state,
        selected_instance,
        &instances,
        detail_width,
        layout,
        cx,
    );

    let (rail_scroll, detail_scroll) = {
        let s = state.read(cx);
        (s.rail_scroll.clone(), s.detail_scroll.clone())
    };
    let (rail, detail) = if split {
        let rail_pane = ui::vertical_scrollbar(
            div()
                .debug_selector(|| "settings-assistant-rail".into())
                .relative()
                .w(px(tokens::ASSISTANT_PROVIDER_RAIL_WIDTH * scale))
                .flex_none()
                .h_full()
                .min_h_0()
                .overflow_hidden()
                .border_r_1()
                .border_color(theme.border)
                .child(
                    div()
                        .id("settings-assistant-rail-scroll")
                        .size_full()
                        .flex()
                        .flex_col()
                        .overflow_y_scroll()
                        .track_scroll(&rail_scroll)
                        .child(rail_content.flex_none().h_auto().min_h_full()),
                ),
            &rail_scroll,
        )
        .into_any_element();
        let detail_pane = ui::vertical_scrollbar(
            div()
                .debug_selector(|| "settings-assistant-detail".into())
                .relative()
                .flex_1()
                .min_w_0()
                .h_full()
                .min_h_0()
                .overflow_hidden()
                .child(
                    div()
                        .id("settings-assistant-detail-scroll")
                        .size_full()
                        .flex()
                        .flex_col()
                        .overflow_y_scroll()
                        .track_scroll(&detail_scroll)
                        .child(
                            div()
                                .flex_none()
                                .w_full()
                                .min_w_0()
                                .h_auto()
                                .min_h_full()
                                .child(detail_inner),
                        ),
                ),
            &detail_scroll,
        )
        .into_any_element();
        (rail_pane, detail_pane)
    } else {
        let rail_pane = div()
            .id("settings-assistant-rail")
            .debug_selector(|| "settings-assistant-rail".into())
            .w_full()
            .min_w_0()
            .border_b_1()
            .border_color(theme.border)
            .child(rail_content)
            .into_any_element();
        let detail_pane = div()
            .debug_selector(|| "settings-assistant-detail".into())
            .flex_1()
            .min_w_0()
            .w_full()
            .child(detail_inner)
            .into_any_element();
        (rail_pane, detail_pane)
    };

    let split_host = div()
        .id("settings-assistant-split")
        .flex()
        .when(split, |d| {
            d.flex_row()
                .items_stretch()
                .h(px(PROVIDER_SPLIT_HEIGHT * scale))
                .overflow_hidden()
        })
        .when(!split, |d| d.flex_col())
        .w_full()
        .min_w_0()
        .border_y_1()
        .border_color(theme.border)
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
                .role(Role::Heading)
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

fn render_provider_detail(
    state: &Entity<AssistantSettingsState>,
    instance: Option<&Instance>,
    instances: &[Instance],
    detail_width: f32,
    layout: AssistantSectionLayout,
    cx: &App,
) -> AnyElement {
    let theme = layout.theme;
    let scale = layout.scale;
    let active = &cx.global::<Settings>().active;
    let dark = active.dark;
    let strings = &active.strings;
    let mono = mono_font(cx);

    let Some(instance) = instance else {
        return div()
            .id("settings-assistant-detail-empty")
            .flex_1()
            .min_w_0()
            .p(px(tokens::SPACE_12XL * scale))
            .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
            .text_color(theme.muted)
            .child(strings.text("assistant.instanceMissing").to_owned())
            .into_any_element();
    };

    let detail_two_col = detail_width >= DETAIL_TWO_COL_MIN_WIDTH * scale;
    let assistant = cx.try_global::<Assistant>();
    let catalog = assistant.and_then(|a| a.catalogs.get(&instance.id));
    let secrets = assistant
        .and_then(|a| a.secrets.get(&instance.id))
        .map(Vec::as_slice);
    let favorites = assistant
        .and_then(|a| a.favorites.get(&instance.id))
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let display_name = instance_display_name(instance);
    let status = provider_status(instance, catalog, secrets, strings);
    let dot_color = tone_dot_color(status.tone, theme, dark);
    let is_checking = matches!(catalog, Some(Catalog::Checking));

    let header = div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(tokens::SPACE_6XL * scale))
        .pb(px(tokens::SPACE_6XL * scale))
        .border_b_1()
        .border_color(theme.border)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(tokens::SPACE_3XL * scale))
                .min_w_0()
                .child(assistant::panel::provider_icon::render_provider_icon(
                    instance.driver,
                    &assistant::panel::provider_icon::instance_badge(instance, instances),
                    tokens::ICON_SIZE_MD * scale,
                    theme,
                ))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(tokens::TEXT_SIZE_BODY * scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.strong)
                        .child(display_name),
                )
                .child(
                    Badge::new(instance.driver.label())
                        .tone(BadgeTone::Neutral)
                        .variant(BadgeVariant::Subtle)
                        .size(BadgeSize::Xs),
                ),
        )
        .child(
            Badge::new(
                strings
                    .text(if instance.enabled {
                        "assistant.stateReady"
                    } else {
                        "assistant.stateDisabled"
                    })
                    .to_owned(),
            )
            .tone(if instance.enabled {
                BadgeTone::Success
            } else {
                BadgeTone::Neutral
            })
            .variant(if instance.enabled {
                BadgeVariant::Soft
            } else {
                BadgeVariant::Outline
            })
            .size(BadgeSize::Xs),
        );

    let refresh_instance = instance.clone();
    let status_section = div()
        .flex()
        .flex_col()
        .gap(px(tokens::SPACE_3XL * scale))
        .child(
            div()
                .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text)
                .child(strings.text("assistant.status").to_owned()),
        )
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
                        .bg(dot_color),
                )
                .child(
                    div()
                        .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                        .text_color(theme.text)
                        .child(status.headline),
                ),
        )
        .children(status.message.map(|message| {
            div()
                .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                .text_color(theme.muted)
                .whitespace_normal()
                .child(message)
        }))
        .child(
            div()
                .flex()
                .pt(px(tokens::SPACE_SM * scale))
                .child(compact_button(
                    "settings-provider-refresh",
                    "settings-provider-refresh".into(),
                    if is_checking {
                        "ph:circle-notch"
                    } else {
                        "ph:arrows-clockwise"
                    },
                    strings
                        .text(if is_checking {
                            "assistant.refreshingProviders"
                        } else {
                            "assistant.refresh"
                        })
                        .to_owned(),
                    is_checking,
                    layout,
                    move |_, cx| refresh_single_provider(refresh_instance.clone(), cx),
                )),
        );

    // Runtime section: binary path and launch arguments only (NO homePath / shadowHomePath).
    let runtime_rows = runtime_summary_rows(instance, strings);
    let mut runtime_section = div()
        .id("settings-provider-runtime")
        .flex()
        .flex_col()
        .gap(px(tokens::SPACE_6XL * scale))
        .pt(px(tokens::SPACE_10XL * scale))
        .border_t_1()
        .border_color(theme.border)
        .child(
            div()
                .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text)
                .child(strings.text("assistant.runtime").to_owned()),
        );
    for (idx, row) in runtime_rows.into_iter().enumerate() {
        let row_id = row.id;
        let tooltip_value = (!row.is_default && !row.is_secret).then(|| row.value.clone());
        let mut value_box = div()
            .id(SharedString::from(format!(
                "settings-runtime-{row_id}-value"
            )))
            .debug_selector(move || format!("settings-runtime-{row_id}-value"))
            .flex_1()
            .min_w_0()
            .px(px(tokens::SPACE_3XL * scale))
            .py(px(tokens::SPACE_XS * scale))
            .rounded(px(tokens::RADIUS_XS))
            .border_1()
            .border_color(theme.border)
            .bg(theme.elevated)
            .font_family(mono)
            .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
            .text_color(if row.is_default {
                theme.muted
            } else {
                theme.text
            })
            .truncate()
            .child(row.value);
        if let Some(full_value) = tooltip_value {
            value_box = value_box.app_tooltip(full_value, "");
        }

        let value_el = div()
            .flex()
            .items_center()
            .gap(px(tokens::SPACE_SM * scale))
            .min_w_0()
            .when(detail_two_col, |d| {
                // Match Stable's `.detail-row-control` (`flex: 0 1 16rem` / `18rem` for secret).
                let control_w = if row.is_secret { 288.0 } else { 256.0 };
                d.w(px(control_w * scale)).flex_none()
            })
            .when(!detail_two_col, |d| d.w_full())
            .when(row.is_secret, |d| {
                d.child(
                    Badge::new(strings.text("assistant.secret").to_owned())
                        .tone(BadgeTone::Warning)
                        .variant(BadgeVariant::Soft)
                        .size(BadgeSize::Xs),
                )
            })
            .child(value_box);

        runtime_section = runtime_section.child(
            div()
                .id(SharedString::from(format!("settings-runtime-{row_id}")))
                .w_full()
                .min_w_0()
                .flex()
                .when(detail_two_col, |d| {
                    d.flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(tokens::SPACE_9XL * scale))
                })
                .when(!detail_two_col, |d| {
                    d.flex_col().gap(px(tokens::SPACE_SM * scale))
                })
                .when(idx > 0, |d| {
                    d.pt(px(tokens::SPACE_6XL * scale))
                        .border_t_1()
                        .border_color(theme.border.opacity(0.55))
                })
                .child(
                    div()
                        .debug_selector(move || format!("settings-runtime-{row_id}-copy"))
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w(px(160.0 * scale))
                        .gap(px(tokens::SPACE_3XS * scale))
                        .child(
                            div()
                                .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.text)
                                .child(row.label),
                        )
                        .child(
                            div()
                                .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                                .text_color(theme.muted)
                                .whitespace_normal()
                                .child(row.hint),
                        ),
                )
                .child(value_el),
        );
    }

    // Environment & Secrets section (+ Add variable + interactive list).
    let feedback_text = state
        .read(cx)
        .secret_feedback
        .as_ref()
        .filter(|(id, _)| id == &instance.id)
        .map(|(_, msg)| msg.clone())
        .unwrap_or_default();
    let add_env_state = state.clone();
    let add_env_instance = instance.id.clone();
    let mut env_section = div()
        .id("settings-provider-environment")
        .flex()
        .flex_col()
        .gap(px(tokens::SPACE_3XL * scale))
        .pt(px(tokens::SPACE_10XL * scale))
        .border_t_1()
        .border_color(theme.border)
        .child(
            div()
                .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text)
                .child(strings.text("assistant.environment").to_owned()),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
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
                        .child(
                            div()
                                .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.text)
                                .child(strings.text("assistant.environmentVariables").to_owned()),
                        )
                        .child(
                            div()
                                .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                                .text_color(theme.muted)
                                .whitespace_normal()
                                .child(strings.text("assistant.environmentDescription").to_owned()),
                        ),
                )
                .child(compact_button(
                    "settings-env-add",
                    "settings-env-add".into(),
                    "ph:plus",
                    strings.text("assistant.addEnvironment").to_owned(),
                    !layout.editable,
                    layout,
                    move |_, cx| {
                        add_env_state.update(cx, |s, cx| {
                            s.begin_add_env(add_env_instance.clone(), cx);
                        });
                    },
                )),
        )
        // Reserved line height so credential/validation feedback never shifts rows below it.
        .child(
            div()
                .id("settings-provider-secret-feedback")
                .role(Role::Alert)
                .min_h(px(tokens::TEXT_SIZE_KICKER
                    * tokens::LINE_HEIGHT_TEXT
                    * scale))
                .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                .text_color(theme.error)
                .whitespace_normal()
                .child(feedback_text),
        );

    for (idx, entry) in instance.environment.iter().enumerate() {
        let remove_instance_obj = instance.clone();
        let remove_entry_name = entry.name.clone();
        let remove_entry_secret = entry.secret;
        let remove_state = state.clone();
        let remove_aria = format!(
            "{} {}",
            strings.text("assistant.removeEnvironment"),
            entry.name
        );

        let remove_btn = IconButton::new(("settings-env-remove", idx), "ph:x", remove_aria)
            .size(px(tokens::CONTROL_HEIGHT_XS * scale))
            .icon_size(px(tokens::ICON_SIZE_XS * scale))
            .icon_color(theme.error)
            .border_color(theme.border)
            .disabled(!layout.editable)
            .on_click(move |_, _, cx| {
                if !cx.has_global::<Assistant>() {
                    return;
                }
                if remove_entry_secret {
                    let _ = runtime::revoke_secret(&remove_instance_obj.id, &remove_entry_name, cx);
                }
                let remaining: Vec<EnvEntry> = remove_instance_obj
                    .environment
                    .iter()
                    .filter(|e| e.name != remove_entry_name)
                    .cloned()
                    .collect();
                match runtime::save_instance_environment(&remove_instance_obj, remaining, cx) {
                    Ok(()) => remove_state.update(cx, |s, cx| {
                        s.secret_feedback = None;
                        cx.notify();
                    }),
                    Err(err) => remove_state.update(cx, |s, cx| {
                        s.secret_feedback = Some((remove_instance_obj.id.clone(), err));
                        cx.notify();
                    }),
                }
            });

        let row_body = if entry.secret {
            let secret_state = secrets
                .and_then(|list| list.iter().find(|(name, _)| name == &entry.name))
                .map(|(_, secret)| secret.clone())
                .unwrap_or(if entry.legacy_blob {
                    Secret::NeedsReauthorization
                } else {
                    Secret::NotConfigured
                });
            let (badge_label, badge_tone) = match secret_state {
                Secret::Value(_) => (strings.text("assistant.stateReady"), BadgeTone::Success),
                Secret::Unavailable(_) => (
                    strings.text("assistant.statusUnavailable"),
                    BadgeTone::Error,
                ),
                Secret::NeedsReauthorization | Secret::Revoked => (
                    strings.text("assistant.statusNeedsAttention"),
                    BadgeTone::Warning,
                ),
                Secret::NotConfigured => {
                    (strings.text("assistant.stateMissing"), BadgeTone::Neutral)
                }
            };
            let paste_instance = instance.id.clone();
            let paste_name = entry.name.clone();
            let paste_state = state.clone();

            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(tokens::SPACE_SM * scale))
                .child(
                    Badge::new(badge_label.to_owned())
                        .tone(badge_tone)
                        .variant(BadgeVariant::Soft)
                        .size(BadgeSize::Xs),
                )
                .child(
                    div()
                        .id(("settings-secret-paste-wrap", idx))
                        .app_tooltip(strings.text("assistant.sensitiveStored").to_owned(), "")
                        .child(compact_button(
                            ("settings-secret-paste", idx),
                            format!("settings-secret-paste-{idx}"),
                            "ph:clipboard-text",
                            strings.text("menu.paste").to_owned(),
                            !layout.editable,
                            layout,
                            move |_, cx| {
                                if !cx.has_global::<Assistant>() {
                                    return;
                                }
                                let value = cx
                                    .read_from_clipboard()
                                    .and_then(|item| item.text())
                                    .map(|text| text.trim().to_owned())
                                    .unwrap_or_default();
                                if value.is_empty() {
                                    return;
                                }
                                match runtime::store_secret(
                                    &paste_instance,
                                    &paste_name,
                                    &value,
                                    cx,
                                ) {
                                    Ok(()) => paste_state.update(cx, |s, cx| {
                                        s.secret_feedback = None;
                                        cx.notify();
                                    }),
                                    Err(failure) => paste_state.update(cx, |s, cx| {
                                        s.secret_feedback =
                                            Some((paste_instance.clone(), failure.to_string()));
                                        cx.notify();
                                    }),
                                }
                                cx.refresh_windows();
                            },
                        )),
                )
                .child(remove_btn)
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(tokens::SPACE_SM * scale))
                .min_w_0()
                .child(
                    Badge::new(strings.text("assistant.plainText").to_owned())
                        .tone(BadgeTone::Neutral)
                        .variant(BadgeVariant::Outline)
                        .size(BadgeSize::Xs),
                )
                .child(
                    div()
                        .min_w_0()
                        .font_family(mono)
                        .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                        .text_color(theme.muted)
                        .whitespace_normal()
                        .child(entry.value.clone().unwrap_or_default()),
                )
                .child(remove_btn)
                .into_any_element()
        };

        env_section = env_section.child(
            div()
                .id(("settings-env-row", idx))
                .debug_selector(move || format!("settings-env-row-{idx}"))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(tokens::SPACE_6XL * scale))
                .py(px(tokens::SPACE_SM * scale))
                .when(idx > 0, |d| {
                    d.border_t_1().border_color(theme.border.opacity(0.55))
                })
                .child(
                    div()
                        .font_family(mono)
                        .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text)
                        .child(entry.name.clone()),
                )
                .child(row_body),
        );
    }

    // Inline `+ Add variable` draft row matching `SettingsAgentInstanceCard.vue`.
    if let Some(draft) = state
        .read(cx)
        .env_draft
        .as_ref()
        .filter(|d| d.instance_id == instance.id)
    {
        let name_field = draft.name.clone();
        let value_field = draft.value.clone();
        let is_secret = draft.secret;
        let toggle_state = state.clone();
        let cancel_state = state.clone();
        let save_state = state.clone();
        let save_instance = instance.clone();
        let save_name_field = name_field.clone();
        let save_value_field = value_field.clone();

        env_section = env_section.child(
            div()
                .id("settings-env-draft-row")
                .debug_selector(|| "settings-env-draft-row".into())
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(tokens::SPACE_SM * scale))
                .pt(px(tokens::SPACE_3XL * scale))
                .when(!instance.environment.is_empty(), |d| {
                    d.border_t_1().border_color(theme.border.opacity(0.55))
                })
                .child(
                    div()
                        .flex_1()
                        .min_w(px(144.0 * scale))
                        .child(ui::text_field(
                            &name_field,
                            "settings-env-draft-name",
                            "VARIABLE_NAME",
                            cx,
                        )),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(176.0 * scale))
                        .child(ui::text_field(
                            &value_field,
                            "settings-env-draft-value",
                            strings.text("assistant.environmentValue").to_owned(),
                            cx,
                        )),
                )
                .child(
                    IconButton::new(
                        "settings-env-draft-secret",
                        if is_secret { "ph:lock" } else { "ph:lock-open" },
                        strings.text(if is_secret {
                            "assistant.sensitiveStored"
                        } else {
                            "assistant.plainText"
                        }),
                    )
                    .size(px(tokens::CONTROL_HEIGHT_XS * scale))
                    .icon_size(px(tokens::ICON_SIZE_XS * scale))
                    .icon_color(if is_secret {
                        theme.primary
                    } else {
                        theme.muted
                    })
                    .border_color(theme.border)
                    .on_click(move |_, _, cx| {
                        toggle_state.update(cx, |s, cx| {
                            if let Some(d) = s.env_draft.as_mut() {
                                d.secret = !d.secret;
                                cx.notify();
                            }
                        });
                    }),
                )
                .child(
                    div()
                        .flex_none()
                        .debug_selector(|| "settings-env-draft-save".into())
                        .child(
                            IconButton::new(
                                "settings-env-draft-save",
                                "ph:check",
                                strings.text("assistant.addEnvironment").to_owned(),
                            )
                            .size(px(tokens::CONTROL_HEIGHT_XS * scale))
                            .icon_size(px(tokens::ICON_SIZE_XS * scale))
                            .icon_color(theme.success)
                            .border_color(theme.border)
                            .on_click(move |_, _, cx| {
                                if !cx.has_global::<Assistant>() {
                                    return;
                                }
                                let raw_name = save_name_field.read(cx).text().trim().to_owned();
                                let raw_value = save_value_field.read(cx).text().trim().to_owned();
                                if raw_name.is_empty()
                                    || raw_name.contains(char::is_whitespace)
                                    || raw_name.contains('=')
                                {
                                    save_state.update(cx, |s, cx| {
                                        s.secret_feedback = Some((
                                            save_instance.id.clone(),
                                            text(cx, "assistant.environmentName"),
                                        ));
                                        cx.notify();
                                    });
                                    return;
                                }
                                if save_instance
                                    .environment
                                    .iter()
                                    .any(|e| e.name.eq_ignore_ascii_case(&raw_name))
                                {
                                    save_state.update(cx, |s, cx| {
                                        s.secret_feedback = Some((
                                            save_instance.id.clone(),
                                            format!("{raw_name}: duplicate"),
                                        ));
                                        cx.notify();
                                    });
                                    return;
                                }
                                let mut next = save_instance.environment.clone();
                                next.push(EnvEntry {
                                    name: raw_name.clone(),
                                    secret: is_secret,
                                    value: (!is_secret).then_some(raw_value.clone()),
                                    legacy_blob: false,
                                });
                                if let Err(err) =
                                    runtime::save_instance_environment(&save_instance, next, cx)
                                {
                                    save_state.update(cx, |s, cx| {
                                        s.secret_feedback = Some((save_instance.id.clone(), err));
                                        cx.notify();
                                    });
                                    return;
                                }
                                if is_secret
                                    && !raw_value.is_empty()
                                    && let Err(failure) = runtime::store_secret(
                                        &save_instance.id,
                                        &raw_name,
                                        &raw_value,
                                        cx,
                                    )
                                {
                                    save_state.update(cx, |s, cx| {
                                        s.secret_feedback =
                                            Some((save_instance.id.clone(), failure.to_string()));
                                        cx.notify();
                                    });
                                    return;
                                }
                                save_state.update(cx, |s, cx| {
                                    s.secret_feedback = None;
                                    s.env_draft = None;
                                    cx.notify();
                                });
                            }),
                        ),
                )
                .child(
                    IconButton::new(
                        "settings-env-draft-cancel",
                        "ph:x",
                        strings.text("common.cancel").to_owned(),
                    )
                    .size(px(tokens::CONTROL_HEIGHT_XS * scale))
                    .icon_size(px(tokens::ICON_SIZE_XS * scale))
                    .icon_color(theme.error)
                    .border_color(theme.border)
                    .on_click(move |_, _, cx| {
                        cancel_state.update(cx, |s, cx| {
                            s.env_draft = None;
                            s.secret_feedback = None;
                            cx.notify();
                        });
                    }),
                ),
        );
    }

    // Models section (collapsible Disclosure + filterable list + custom/hidden badges).
    // The total model count sits once in the Disclosure header badge; extra summary
    // text renders only when favorites or hidden models add detail beyond the total.
    let reported: &[Model] = match catalog {
        Some(Catalog::Ready(models)) => models.as_slice(),
        _ => &[],
    };
    let all_models = settings_models(instance, reported, favorites);
    let total_models = all_models.len();
    let favorite_count = all_models.iter().filter(|m| m.is_favorite).count();
    let hidden_count = all_models.iter().filter(|m| m.is_hidden).count();
    let mut extra_summary_parts = Vec::new();
    if favorite_count > 0 {
        extra_summary_parts.push(strings.count("assistant.favoriteCount", favorite_count));
    }
    if hidden_count > 0 {
        extra_summary_parts.push(
            strings
                .text("assistant.hiddenCount")
                .replace("{count}", &hidden_count.to_string()),
        );
    }

    let models_expanded = state.read(cx).models_expanded;
    let model_filter = state.read(cx).model_filter.clone();
    let filter_query = model_filter.read(cx).text(cx).to_owned();
    let filtered_models = filter_models(&all_models, &filter_query);

    let mut models_body: Vec<AnyElement> = Vec::new();
    if !extra_summary_parts.is_empty() {
        models_body.push(
            div()
                .debug_selector(|| "settings-models-extra-summary".into())
                .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                .text_color(theme.muted)
                .child(extra_summary_parts.join(" · "))
                .into_any_element(),
        );
    }

    if total_models > 8 || !filter_query.trim().is_empty() {
        models_body.push(
            div()
                .w_full()
                .max_w(px(tokens::CONTENT_WIDTH_XS * scale))
                .child(ui::search_field(
                    &model_filter,
                    "settings-assistant-models-filter",
                    strings.text("assistant.filterModels").to_owned(),
                    strings.text("search.clearSearchLabel").to_owned(),
                    cx,
                ))
                .into_any_element(),
        );
    }

    if filtered_models.is_empty() {
        models_body.push(
            div()
                .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                .text_color(theme.muted)
                .whitespace_normal()
                .child(
                    strings
                        .text(if filter_query.trim().is_empty() {
                            "assistant.noReportedModels"
                        } else {
                            "assistant.noModelsFound"
                        })
                        .to_owned(),
                )
                .into_any_element(),
        );
    } else {
        let mut list = div()
            .id("settings-assistant-models-list")
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .border_t_1()
            .border_color(theme.border);
        for (idx, model) in filtered_models.into_iter().enumerate() {
            let show_slug = model.label != model.id;
            list = list.child(
                div()
                    .id(("settings-model-row", idx))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(tokens::SPACE_3XL * scale))
                    .py(px(tokens::SPACE_SM * scale))
                    .when(idx > 0, |d| {
                        d.border_t_1().border_color(theme.border.opacity(0.45))
                    })
                    .when(model.is_hidden, |d| d.opacity(tokens::OPACITY_MUTED))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_baseline()
                            .flex_1()
                            .min_w_0()
                            .gap(px(tokens::SPACE_SM * scale))
                            .child(
                                div()
                                    .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                                    .text_color(theme.text)
                                    .child(model.label),
                            )
                            .when(show_slug, |d| {
                                d.child(
                                    div()
                                        .font_family(mono)
                                        .text_size(px(tokens::TEXT_SIZE_CAPTION * scale))
                                        .text_color(theme.dimmed)
                                        .child(model.id),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(tokens::SPACE_SM * scale))
                            .when(model.is_custom, |d| {
                                d.child(
                                    Badge::new(strings.text("assistant.customModelTag").to_owned())
                                        .tone(BadgeTone::Primary)
                                        .variant(BadgeVariant::Subtle)
                                        .size(BadgeSize::Xs),
                                )
                            })
                            .when(model.is_hidden, |d| {
                                d.child(
                                    Badge::new(strings.text("assistant.hiddenModels").to_owned())
                                        .tone(BadgeTone::Neutral)
                                        .variant(BadgeVariant::Outline)
                                        .size(BadgeSize::Xs),
                                )
                            }),
                    ),
            );
        }
        models_body.push(list.into_any_element());
    }

    let toggle_state = state.clone();
    let models_section = div()
        .id("settings-provider-models")
        .pt(px(tokens::SPACE_10XL * scale))
        .border_t_1()
        .border_color(theme.border)
        .child(
            Disclosure::new(
                "settings-assistant-models-disclosure",
                strings.text("assistant.modelsSection").to_owned(),
                models_expanded,
                move |next, _, cx| {
                    toggle_state.update(cx, |s, cx| {
                        s.models_expanded = next;
                        cx.notify();
                    });
                },
            )
            .caret_side(CaretSide::Trailing)
            .badge(
                Badge::new(strings.count("assistant.modelCount", total_models))
                    .tone(BadgeTone::Neutral)
                    .variant(BadgeVariant::Soft)
                    .size(BadgeSize::Xs),
            )
            .children(models_body),
        );

    div()
        .id("settings-assistant-detail-body")
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .gap(px(tokens::SPACE_10XL * scale))
        .p(px(tokens::SPACE_12XL * scale))
        .child(header)
        .child(status_section)
        .child(runtime_section)
        .child(env_section)
        .child(models_section)
        .into_any_element()
}

fn render_mcp_band(
    guide_focus: &FocusHandle,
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
    let currently_enabled = active.agent_mcp;
    let primary_btn = action_button(
        "settings-mcp-primary",
        ActionButtonSpec {
            debug_name: "settings-mcp-primary".into(),
            icon: primary_icon,
            label: primary_label,
            primary: primary_solid,
            disabled: !layout.editable || mcp.busy,
            dark,
        },
        layout,
        move |window, cx| {
            if !can_edit_settings(cx) {
                return;
            }
            if needs_repair {
                if cx.has_global::<Assistant>() {
                    runtime::repair(cx);
                    assistant::panel::open_guide(window, cx);
                }
            } else {
                Settings::set_agent_mcp(!currently_enabled, cx);
            }
        },
    );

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
                        .role(Role::Status)
                        .aria_label(SharedString::from(mcp.label.clone()))
                        .flex()
                        .items_center()
                        .gap(px(tokens::SPACE_XL * scale))
                        .min_w_0()
                        .child(
                            svg()
                                .path(mcp.icon)
                                .size(px(tokens::ICON_SIZE_MD * scale))
                                .flex_none()
                                .text_color(mcp.icon_color),
                        )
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
            .child(action_button(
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
            ))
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
            div()
                .id("settings-section-mcp-heading")
                .role(Role::Heading)
                .aria_label(title.clone())
                .font_family(layout.display_font)
                .text_size(px(tokens::TEXT_SIZE_TITLE_LG * scale))
                .font_weight(FontWeight::NORMAL)
                .text_color(theme.strong)
                .child(title),
        )
        .child(status_card)
        .child(details_dl)
        .children(install_callout)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        assistant::providers::EnvEntry,
        shell::catalog::{LANGUAGES, Strings},
    };
    use gpui::{Modifiers, Render, TestAppContext, VisualTestContext, size};
    use std::path::PathBuf;

    fn sample_instance(driver: Driver, id: &str, enabled: bool) -> Instance {
        Instance {
            id: id.into(),
            driver,
            display_name: format!("{} Test", driver.label()),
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

    #[test]
    fn runtime_rows_never_expose_folder_or_home_path_fields() {
        let strings = Strings::default();
        let forbidden = [
            "/tmp/forbidden-account-folder",
            "homePath",
            "shadowHomePath",
            "CODEX_HOME",
            "CLAUDE_CONFIG_DIR",
            "PI_CODING_AGENT_DIR",
            strings.text("assistant.codexHomePath"),
            strings.text("assistant.claudeHomePath"),
            strings.text("assistant.piHomePath"),
            strings.text("assistant.shadowHomePath"),
        ];
        for driver in Driver::ALL {
            let instance = sample_instance(driver, driver.id(), true);
            let rows = runtime_summary_rows(&instance, &strings);
            let ids: Vec<&str> = rows.iter().map(|row| row.id).collect();
            assert_eq!(ids, ["binary-path", "launch-args"]);
            for row in &rows {
                for term in forbidden {
                    assert!(
                        !row.label.contains(term)
                            && !row.hint.contains(term)
                            && !row.value.contains(term),
                        "{driver:?} row {} leaked forbidden folder term {term:?}: {row:?}",
                        row.id
                    );
                }
            }
            let status = provider_status(&instance, None, None, &strings);
            for term in forbidden {
                assert!(
                    !status.headline.contains(term)
                        && !status
                            .message
                            .as_deref()
                            .is_some_and(|msg| msg.contains(term)),
                    "{driver:?} status leaked forbidden folder term {term:?}: {status:?}"
                );
            }
        }
    }

    #[test]
    fn provider_status_maps_all_tones_accurately() {
        let strings = Strings::default();
        let disabled = sample_instance(Driver::Claude, "claude", false);
        assert_eq!(
            provider_status(&disabled, None, None, &strings).tone,
            ProviderTone::Disabled
        );

        let enabled = sample_instance(Driver::Codex, "codex", true);
        assert_eq!(
            provider_status(&enabled, Some(&Catalog::Checking), None, &strings).tone,
            ProviderTone::Checking
        );
        assert_eq!(
            provider_status(&enabled, Some(&Catalog::Ready(Vec::new())), None, &strings).tone,
            ProviderTone::Ready
        );
        let missing = provider_status(
            &enabled,
            Some(&Catalog::Failed("Missing".into())),
            None,
            &strings,
        );
        assert_eq!(missing.tone, ProviderTone::Error);
        assert_eq!(missing.headline, strings.text("assistant.statusNotFound"));

        let mut secret_args = enabled.clone();
        secret_args.launch_args_secret = true;
        assert_eq!(
            provider_status(&secret_args, None, None, &strings).tone,
            ProviderTone::Warning
        );

        let needs_reauth = vec![("OPENAI_API_KEY".to_owned(), Secret::NeedsReauthorization)];
        assert_eq!(
            provider_status(&enabled, None, Some(&needs_reauth), &strings).tone,
            ProviderTone::Warning
        );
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
            "dialogs.agentAssistant.codexMissing",
            "dialogs.agentAssistant.claudeMissing",
            "dialogs.agentAssistant.piMissing",
            "dialogs.agentAssistant.secureStorageUnavailable",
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
            div()
                .size_full()
                .bg(theme.chrome)
                .flex()
                .flex_col()
                .children(sections)
                .children(assistant::panel::guide_dialog(window, cx))
        }
    }

    fn setup_host(cx: &mut TestAppContext) -> (Entity<AssistantSettingsHost>, VisualTestContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            runtime::install_with(None, false, Vec::new(), cx);
            let assistant = cx.global_mut::<Assistant>();
            assistant.instances = Some(vec![
                sample_instance(Driver::Codex, "codex", true),
                sample_instance(Driver::Claude, "claude", false),
            ]);
            assistant.catalogs.insert(
                "codex".into(),
                Catalog::Ready(vec![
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
                ]),
            );
            assistant.guide.server = "evb_viewer".into();
            assistant.guide.url = "http://127.0.0.1:38671".into();
        });
        let handle = cx.open_window(size(px(900.), px(1200.)), |_, cx| {
            let state = AssistantSettingsState::new(cx);
            AssistantSettingsHost { state }
        });
        let host = handle.entity(cx).unwrap();
        let mut visual = VisualTestContext::from_window(handle.into(), cx);
        visual.refresh().unwrap();
        visual.run_until_parked();
        (host, visual)
    }

    #[gpui::test]
    fn external_mcp_guide_opens_from_settings_and_restores_focus(cx: &mut TestAppContext) {
        let (_, mut cx) = setup_host(cx);
        cx.simulate_resize(size(px(900.), px(1600.)));
        cx.update(|window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
        });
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
        let selected = host.read_with(&cx, |h, cx| h.state.read(cx).selected_instance_id.clone());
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
    fn runtime_long_binary_path_does_not_crush_label_column(cx: &mut TestAppContext) {
        let (_host, mut cx) = setup_host(cx);
        cx.update(|_, cx| {
            let assistant = cx.global_mut::<Assistant>();
            if let Some(instances) = assistant.instances.as_mut()
                && let Some(first) = instances.first_mut()
            {
                first.binary_path = Some(PathBuf::from(
                    "/home/example/.local/share/assistant-providers/openai/codex/versions/2026-12-22/linux-x64/release/bin/codex-cli.mjs",
                ));
            }
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let detail = cx.debug_bounds("settings-assistant-detail").unwrap();
        let copy = cx
            .debug_bounds("settings-runtime-binary-path-copy")
            .unwrap();
        let value = cx
            .debug_bounds("settings-runtime-binary-path-value")
            .unwrap();
        assert!(
            f32::from(copy.size.width) >= 160.0,
            "runtime label column must not collapse beside a long binary path: copy={copy:?} value={value:?} detail={detail:?}"
        );
        assert!(
            f32::from(copy.size.height) < 80.0,
            "runtime label column must not wrap letter-by-letter: copy={copy:?}"
        );
        assert!(
            f32::from(value.right()) <= f32::from(detail.right()) + 1.0,
            "runtime value box must stay inside detail pane: value={value:?} detail={detail:?}"
        );
    }

    #[gpui::test]
    fn add_variable_draft_saves_new_env_row_and_avoids_duplicate_models_count(
        cx: &mut TestAppContext,
    ) {
        let (host, mut cx) = setup_host(cx);
        // Clear hidden models so only total model count applies: no duplicate summary line below header.
        cx.update(|_, cx| {
            let assistant = cx.global_mut::<Assistant>();
            if let Some(instances) = assistant.instances.as_mut()
                && let Some(first) = instances.first_mut()
            {
                first.hidden_models.clear();
            }
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            cx.debug_bounds("settings-models-extra-summary").is_none(),
            "Models section must not duplicate the model count when no favorites/hidden exist"
        );

        // Scroll the detail pane down to Environment & Models: the left Providers rail
        // must stay pinned at identical bounds while the detail pane scrolls independently.
        let rail_before = cx.debug_bounds("settings-assistant-rail").unwrap();
        let codex_row_before = cx.debug_bounds("settings-provider-row-codex").unwrap();
        cx.update(|window, cx| {
            host.read(cx)
                .state
                .read(cx)
                .detail_scroll
                .scroll_to_bottom();
            window.refresh();
            window.draw(cx).clear(cx);
        });
        assert_eq!(
            cx.debug_bounds("settings-assistant-rail").unwrap(),
            rail_before,
            "sticky Providers rail container must stay pinned while detail pane scrolls"
        );
        assert_eq!(
            cx.debug_bounds("settings-provider-row-codex").unwrap(),
            codex_row_before,
            "sticky Providers rail rows must stay visible while detail pane scrolls"
        );

        // Clicking + Add variable opens the draft row; saving appends the new entry to the instance.
        let add_btn = cx
            .debug_bounds("settings-env-add")
            .expect("+ Add variable button should render");
        cx.simulate_click(add_btn.center(), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| {
            host.read(cx)
                .state
                .read(cx)
                .detail_scroll
                .scroll_to_bottom();
            window.refresh();
            window.draw(cx).clear(cx);
        });
        assert!(
            cx.debug_bounds("settings-env-draft-row").is_some(),
            "draft row should mount after clicking + Add variable"
        );

        cx.update(|window, cx| {
            let state = host.read(cx).state.clone();
            let draft = state.read(cx).env_draft.as_ref().unwrap();
            let name_field = draft.name.clone();
            let value_field = draft.value.clone();
            name_field.update(cx, |f, cx| f.set_text("CUSTOM_API_HOST", window, cx));
            value_field.update(cx, |f, cx| f.set_text("https://local.test", window, cx));
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            host.read(cx)
                .state
                .read(cx)
                .detail_scroll
                .scroll_to_bottom();
            window.refresh();
            window.draw(cx).clear(cx);
        });

        let save_btn = cx
            .debug_bounds("settings-env-draft-save")
            .expect("draft save button should render");
        cx.simulate_click(save_btn.center(), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let saved_names: Vec<String> = cx.update(|_, cx| {
            cx.global::<Assistant>().instances.as_ref().unwrap()[0]
                .environment
                .iter()
                .map(|e| e.name.clone())
                .collect()
        });
        assert!(
            saved_names.iter().any(|n| n == "CUSTOM_API_HOST"),
            "saved env list should include CUSTOM_API_HOST: {saved_names:?}"
        );
    }

    #[gpui::test]
    fn assistant_settings_focus_ring_does_not_shift_control_bounds(cx: &mut TestAppContext) {
        let (_host, mut cx) = setup_host(cx);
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
}
