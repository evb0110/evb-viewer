//! The provider manager of Settings: what `SettingsAgentPanel.vue`,
//! `SettingsAgentInstanceCard.vue` and `SettingsAgentAddProviderModal.vue`
//! keep and do. A field holds a draft until Enter or the loss of focus; each
//! committed change goes through `assistant::runtime` to the profile's file.
use super::{can_edit_settings, text};
use crate::{
    assistant::{
        chat::Notice,
        providers::{
            Driver, EnvEntry, Instance,
            store::{self, LAUNCH_ARGS, Refused, Values},
        },
        runtime::{self, Assistant},
        secrets::Secret,
    },
    field::Field,
    shell::settings::Settings,
    ui,
};
use gpui::{
    App, Context, Entity, FocusHandle, Focusable as _, Pixels, ScrollHandle, Subscription, Window,
    point, prelude::*, px,
};
use std::{cell::Cell, rc::Rc};

/// The plain text settings of an instance, in the order they are shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Setting {
    DisplayName,
    BinaryPath,
    HomePath,
    ShadowHomePath,
    LaunchArgs,
}

impl Setting {
    pub(super) const ALL: [Self; 5] = [
        Self::DisplayName,
        Self::BinaryPath,
        Self::HomePath,
        Self::ShadowHomePath,
        Self::LaunchArgs,
    ];

    pub(super) fn id(self) -> &'static str {
        match self {
            Self::DisplayName => "settings-display-name",
            Self::BinaryPath => "settings-binary-path",
            Self::HomePath => "settings-home-path",
            Self::ShadowHomePath => "settings-shadow-home-path",
            Self::LaunchArgs => "settings-launch-args",
        }
    }

    pub(super) fn label(self, driver: Driver) -> &'static str {
        match (self, driver) {
            (Self::DisplayName, _) => "assistant.displayName",
            (Self::BinaryPath, _) => "assistant.binaryPath",
            (Self::HomePath, Driver::Codex) => "assistant.codexHomePath",
            (Self::HomePath, Driver::Claude) => "assistant.claudeHomePath",
            (Self::HomePath, Driver::Pi) => "assistant.piHomePath",
            (Self::ShadowHomePath, _) => "assistant.shadowHomePath",
            (Self::LaunchArgs, _) => "assistant.launchArgs",
        }
    }

    pub(super) fn hint(self, driver: Driver) -> Option<&'static str> {
        Some(match (self, driver) {
            (Self::DisplayName, _) => return None,
            (Self::BinaryPath, Driver::Codex) => "assistant.codexBinaryPathHint",
            (Self::BinaryPath, Driver::Claude) => "assistant.claudeBinaryPathHint",
            (Self::BinaryPath, Driver::Pi) => "assistant.piBinaryPathHint",
            (Self::HomePath, Driver::Codex) => "assistant.codexHomePathHint",
            (Self::HomePath, Driver::Claude) => "assistant.claudeHomePathHint",
            (Self::HomePath, Driver::Pi) => "assistant.piHomePathHint",
            (Self::ShadowHomePath, _) => "assistant.shadowHomePathHint",
            (Self::LaunchArgs, Driver::Codex) => "assistant.codexLaunchArgsHint",
            (Self::LaunchArgs, Driver::Claude) => "assistant.claudeLaunchArgsHint",
            (Self::LaunchArgs, Driver::Pi) => "assistant.piLaunchArgsHint",
        })
    }

    pub(super) fn placeholder(self, driver: Driver) -> &'static str {
        match (self, driver) {
            (Self::DisplayName, _) => driver.label(),
            (Self::BinaryPath, _) => driver.id(),
            (Self::HomePath, Driver::Codex) => "~/.codex",
            (Self::HomePath, Driver::Claude) => "~/.claude",
            (Self::HomePath, Driver::Pi) => "~/.pi/agent",
            (Self::ShadowHomePath, _) => "~/.codex-evb/personal",
            (Self::LaunchArgs, _) => "",
        }
    }

    /// Only Codex has a home for one account beside the shared one.
    pub(super) fn applies(self, driver: Driver) -> bool {
        self != Self::ShadowHomePath || driver == Driver::Codex
    }

    /// What is saved of the text in its field. The launch arguments stay as they were typed.
    fn saved(self, text: &str) -> &str {
        match self {
            Self::LaunchArgs => text,
            _ => text.trim(),
        }
    }

    fn read(self, instance: &Instance) -> String {
        let path = |path: &Option<std::path::PathBuf>| {
            path.as_ref()
                .map_or_else(String::new, |p| p.to_string_lossy().into_owned())
        };
        match self {
            Self::DisplayName => instance.display_name.clone(),
            Self::BinaryPath => path(&instance.binary_path),
            Self::HomePath => path(&instance.home_path),
            Self::ShadowHomePath => path(&instance.shadow_home_path),
            Self::LaunchArgs => instance.launch_args.clone().unwrap_or_default(),
        }
    }

    fn write(self, instance: &mut Instance, text: String) {
        let path = |text: String| (!text.is_empty()).then(|| text.into());
        match self {
            Self::DisplayName => instance.display_name = text,
            Self::BinaryPath => instance.binary_path = path(text),
            Self::HomePath => instance.home_path = path(text),
            Self::ShadowHomePath => instance.shadow_home_path = path(text),
            Self::LaunchArgs => instance.launch_args = (!text.is_empty()).then_some(text),
        }
    }
}

/// One variable as the page edits it.
pub(super) struct EnvRow {
    pub(super) id: usize,
    pub(super) name: Entity<Field>,
    pub(super) value: Entity<Field>,
    pub(super) secret: bool,
    /// Its secret value is stored: it can be replaced or removed, not renamed.
    pub(super) configured: bool,
    legacy_blob: bool,
    stored: bool,
    _blur: [Subscription; 2],
}

/// The fields of the shown instance.
pub(super) struct Detail {
    /// The instance the drafts were last brought in line with.
    pub(super) seen: Instance,
    language: usize,
    fields: Vec<Entity<Field>>,
    pub(super) accent: Entity<Field>,
    pub(super) slug: Entity<Field>,
    pub(super) name: Entity<Field>,
    /// The launch arguments are, or will be when entered, a secret.
    pub(super) secret_args: bool,
    pub(super) args_error: Option<Notice>,
    pub(super) rows: Vec<EnvRow>,
    /// The saved variables the rows were last brought in line with.
    environment: Vec<EnvEntry>,
    _blur: Vec<Subscription>,
}

impl Detail {
    pub(super) fn field(&self, setting: Setting) -> &Entity<Field> {
        &self.fields[setting as usize]
    }
}

pub(super) struct AddForm {
    pub(super) driver: Driver,
    pub(super) accent: Option<String>,
    fields: Vec<Entity<Field>>,
    pub(super) id: Entity<Field>,
    /// The id last derived from the name; another text is the user's own.
    derived: String,
    pub(super) secret_args: bool,
    pub(super) attempted: bool,
    pub(super) drivers: [FocusHandle; 3],
    _name: Subscription,
}

impl AddForm {
    pub(super) fn field(&self, setting: Setting) -> &Entity<Field> {
        &self.fields[setting as usize]
    }
}

pub(super) enum Kind {
    Add(AddForm),
    /// Reset for a default slot, Delete for any other instance.
    Remove {
        id: String,
        name: String,
        reset: bool,
        selected: Option<usize>,
    },
}

pub(super) struct Modal {
    pub(super) kind: Kind,
    pub(super) focus: FocusHandle,
    previous: Option<FocusHandle>,
}

/// Where the list and the form were laid out on the page.
#[derive(Clone, Copy, Default)]
pub(super) struct Split {
    /// Below the start of the page's content, whatever its scroll.
    pub(super) top: Pixels,
    pub(super) height: Pixels,
    pub(super) rail: Pixels,
}

impl Split {
    /// How far down the list moves to stay in view (`position: sticky`).
    pub(super) fn sticky(self, page: &ScrollHandle) -> Pixels {
        let room = (self.height - self.rail).max(px(0.));
        (-page.offset().y - self.top).clamp(px(0.), room)
    }
}

/// UI state owned by `SettingsPage` for the provider manager.
pub(super) struct AssistantSettingsState {
    pub(super) selected_instance_id: Option<String>,
    pub(super) model_filter: Entity<ui::SearchField>,
    /// The last change that was not saved.
    pub(super) error: Option<String>,
    /// Why the variables on the page cannot be saved, shown beside them.
    pub(super) environment_error: Option<String>,
    pub(super) detail: Option<Detail>,
    pub(super) adding_model: bool,
    pub(super) model_error: Option<&'static str>,
    pub(super) accent_popover: Entity<ui::Popover>,
    pub(super) modal: Option<Modal>,
    /// The scroll of the whole page: the list stays in view beside a long form.
    pub(super) page_scroll: ScrollHandle,
    pub(super) guide_focus: FocusHandle,
    /// The External MCP section is unfolded.
    pub(super) mcp_open: bool,
    pub(super) split: Rc<Cell<Split>>,
    next_row: usize,
    _subscriptions: Vec<Subscription>,
    window: gpui::AnyWindowHandle,
    /// A secret of this page is on its way to the credential service.
    pub(super) storing: bool,
    /// A change of a secret field that waits for that.
    waiting: bool,
    /// `Assistant::unremoved` as this page last showed it.
    unremoved: u64,
}

/// The provider instances the page shows.
pub(super) fn instances(cx: &App) -> Vec<Instance> {
    cx.try_global::<Assistant>()
        .and_then(|a| a.instances.clone())
        .unwrap_or_default()
}

/// Whether the providers can be changed now. A file this version cannot read is not changed.
pub(super) fn may_edit(cx: &App) -> bool {
    can_edit_settings(cx)
        && cx
            .try_global::<Assistant>()
            .is_some_and(|a| a.instances_error.is_none())
}

fn language(cx: &App) -> usize {
    cx.global::<Settings>().active.strings.language
}

fn unremoved(cx: &App) -> u64 {
    cx.try_global::<Assistant>().map_or(0, |a| a.unremoved)
}

/// Until it was read, a secret may have a value.
fn may_be_stored(secrets: &[(String, Secret)], name: &str) -> bool {
    let secret = secrets.iter().find(|(known, _)| known == name);
    secret.is_none_or(|(_, secret)| is_stored(Some(secret)))
}

/// Whether a secret has a value, which may be locked away for now.
fn is_stored(secret: Option<&Secret>) -> bool {
    matches!(secret, Some(Secret::Value(_) | Secret::Unavailable(_)))
}

pub(super) fn args_configured(instance: &Instance, cx: &App) -> bool {
    instance.launch_args_secret
        && is_stored(
            cx.try_global::<Assistant>()
                .and_then(|a| a.launch_args.get(&instance.id)),
        )
}

fn field(initial: &str, label: &'static str, mono: bool, cx: &mut App) -> Entity<Field> {
    let label = text(cx, label);
    cx.new(|cx| {
        let mut field = Field::inline_search(initial, label, cx);
        field.rest();
        if mono { field.monospace(cx) } else { field }
    })
}

fn set(field: &Entity<Field>, text: &str, cx: &mut App) {
    if field.read(cx).text() != text {
        field.update(cx, |field, cx| {
            if text.is_empty() {
                // With its undo steps, which may hold a secret.
                field.clear_text(cx);
            } else {
                field.sync_text(text, false, None, cx);
                field.rest();
            }
        });
    }
}

fn read(field: &Entity<Field>, cx: &App) -> String {
    field.read(cx).text().to_owned()
}

impl AssistantSettingsState {
    pub(super) fn new(
        page_scroll: ScrollHandle,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        let filter_label = text(cx, "assistant.filterModels");
        let model_filter = ui::SearchField::new("", filter_label, cx);
        let accent_popover = ui::Popover::new(cx);
        cx.new(|cx| {
            let subscriptions = vec![
                cx.subscribe(&model_filter, |_, _, _: &ui::SearchChanged, cx| cx.notify()),
                cx.observe(&accent_popover, |_, _, cx| cx.notify()),
                cx.observe_global_in::<Assistant>(window, Self::sync),
            ];
            let mut state = Self {
                selected_instance_id: None,
                model_filter,
                error: None,
                environment_error: None,
                detail: None,
                adding_model: false,
                model_error: None,
                accent_popover,
                modal: None,
                page_scroll,
                guide_focus: cx.focus_handle(),
                mcp_open: cx.global::<Settings>().active.agent_mcp,
                split: Rc::default(),
                next_row: 0,
                window: window.window_handle(),
                storing: false,
                waiting: false,
                unremoved: unremoved(cx),
                _subscriptions: subscriptions,
            };
            state.sync(window, cx);
            // "Checked 2m ago" grows older while the page is open.
            cx.spawn(async move |state, cx| {
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(30))
                        .await;
                    if state.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            })
            .detach();
            state
        })
    }

    /// Brings the drafts in line with the saved instance. A field follows only
    /// a change of its own setting, so a draft elsewhere is kept.
    pub(super) fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let unremoved = unremoved(cx);
        if self.unremoved != unremoved {
            self.unremoved = unremoved;
            let strings = &cx.global::<Settings>().active.strings;
            self.error = Some(Refused::SecretNotRemoved.render(strings));
            cx.notify();
        }
        let instances = instances(cx);
        let wanted = self.selected_instance_id.as_deref();
        let Some(instance) = instances
            .iter()
            .find(|i| Some(i.id.as_str()) == wanted)
            .or(instances.first())
            .cloned()
        else {
            self.detail = None;
            return;
        };
        let current = self
            .detail
            .as_ref()
            .filter(|d| d.seen.id == instance.id && d.language == language(cx));
        if current.is_none() {
            self.show(instance, window, cx);
            return;
        }
        if self.rows_edited(cx) {
            self.follow_secrets(cx);
        } else {
            self.follow_rows(&instance, window, cx);
        }
        let storing = self.storing;
        let Some(detail) = &mut self.detail else {
            return;
        };
        let seen = std::mem::replace(&mut detail.seen, instance.clone());
        for setting in Setting::ALL {
            // The text of a secret that is being stored stays until the answer.
            let held = storing && setting == Setting::LaunchArgs;
            if !held && setting.read(&seen) != setting.read(&instance) {
                set(detail.field(setting), &setting.read(&instance), cx);
            }
        }
        if seen.launch_args_secret != instance.launch_args_secret {
            detail.secret_args = instance.launch_args_secret;
            let field = detail.field(Setting::LaunchArgs).clone();
            if !storing {
                set(&field, &Setting::LaunchArgs.read(&instance), cx);
            }
            field.update(cx, |f, cx| f.set_masked(instance.launch_args_secret, cx));
        }
        if seen.accent_color != instance.accent_color {
            let color = instance.accent_color.as_deref().unwrap_or_default();
            set(&detail.accent, color, cx);
        }
        cx.notify();
    }

    fn show(&mut self, instance: Instance, window: &mut Window, cx: &mut Context<Self>) {
        let mut blur = Vec::new();
        let fields: Vec<_> = Setting::ALL
            .into_iter()
            .map(|setting| {
                let mono = setting != Setting::DisplayName;
                let field = field(
                    &setting.read(&instance),
                    setting.label(instance.driver),
                    mono,
                    cx,
                );
                let focus = field.focus_handle(cx);
                blur.push(cx.on_blur(&focus, window, move |this, _, cx| {
                    this.commit(setting, cx);
                    if let Some(detail) = &this.detail {
                        detail.field(setting).clone().update(cx, |f, _| f.rest());
                    }
                }));
                field
            })
            .collect();
        fields[Setting::LaunchArgs as usize]
            .update(cx, |f, cx| f.set_masked(instance.launch_args_secret, cx));
        let color = instance.accent_color.clone().unwrap_or_default();
        let accent = field(&color, "assistant.accentColor", true, cx);
        blur.push(
            cx.on_blur(&accent.focus_handle(cx), window, |this, window, cx| {
                this.commit_accent(window, cx);
            }),
        );
        self.detail = Some(Detail {
            language: language(cx),
            fields,
            accent,
            slug: field("", "assistant.customModelSlug", true, cx),
            name: field("", "assistant.customModelName", false, cx),
            secret_args: instance.launch_args_secret,
            args_error: None,
            rows: Vec::new(),
            environment: Vec::new(),
            seen: instance.clone(),
            _blur: blur,
        });
        self.environment_error = None;
        self.adding_model = false;
        self.model_error = None;
        self.follow_rows(&instance, window, cx);
        cx.notify();
    }

    pub(super) fn select(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_all(window, cx);
        if self.selected_instance_id.as_deref() == Some(id.as_str()) {
            return;
        }
        self.selected_instance_id = Some(id.clone());
        // Show the new provider from its first field.
        let top = -self.split.get().top;
        let offset = self.page_scroll.offset();
        if offset.y < top {
            self.page_scroll.set_offset(point(offset.x, top));
        }
        self.model_filter
            .update(cx, |field, cx| field.set_text("", window, cx));
        if cx.has_global::<Assistant>() {
            runtime::refresh_secrets(&id, cx);
        }
        self.sync(window, cx);
        cx.notify();
    }

    /// Shows why the file does not have the change, if so.
    fn saved(&mut self, result: Result<(), Refused>, cx: &mut Context<Self>) -> bool {
        let saved = result.is_ok();
        self.error = result
            .err()
            .map(|error| error.render(&cx.global::<Settings>().active.strings));
        cx.notify();
        saved
    }

    /// Changes the shown instance, except for new values of its secret fields. A field left
    /// while nothing may be changed keeps its text.
    fn edit(&mut self, change: impl FnOnce(&mut Instance), cx: &mut Context<Self>) -> bool {
        let Some(detail) = self.detail.as_ref().filter(|_| may_edit(cx)) else {
            return false;
        };
        let result = runtime::edit_instance(&detail.seen.id, change, cx);
        self.saved(result, cx)
    }

    /// Saves every draft, as a click elsewhere on the page does in Stable.
    pub(super) fn commit_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for setting in Setting::ALL {
            self.commit(setting, cx);
        }
        self.commit_accent(window, cx);
        self.commit_environment(window, cx);
    }

    pub(super) fn commit(&mut self, setting: Setting, cx: &mut Context<Self>) {
        let Some(detail) = &self.detail else {
            return;
        };
        let field = detail.field(setting).clone();
        // An IME preedit is provisional; only committed text is saved.
        let Some(raw) = field.read(cx).entry().map(str::to_owned) else {
            return;
        };
        if setting == Setting::LaunchArgs && self.storing {
            self.waiting = true;
            return;
        }
        if setting == Setting::LaunchArgs && detail.secret_args {
            if !raw.is_empty() {
                self.store_args(raw, false, cx);
            }
            return;
        }
        let text = match setting.saved(&raw) {
            "" if setting == Setting::DisplayName => detail.seen.driver.label().into(),
            text => text.to_owned(),
        };
        let changed = text != setting.read(&detail.seen);
        set(&field, &text, cx);
        if changed
            && self.edit(|i| setting.write(i, text), cx)
            && setting == Setting::LaunchArgs
            && let Some(detail) = &mut self.detail
        {
            detail.args_error = None;
        }
    }

    /// Stores the text of the launch arguments as their secret. It stays in the field until then.
    /// `plain`: a value that is not stored leaves them plain.
    fn store_args(&mut self, value: String, plain: bool, cx: &mut Context<Self>) {
        let Some(detail) = self.detail.as_mut().filter(|_| may_edit(cx)) else {
            return;
        };
        detail.args_error = None;
        let id = detail.seen.id.clone();
        let change = |i: &mut Instance| {
            i.launch_args_secret = true;
            i.launch_args = None;
        };
        let values = vec![(LAUNCH_ARGS.into(), value.clone())];
        let told = runtime::store_values(&id, values, change, cx);
        self.when_stored(told, cx, move |this, result, _, cx| {
            let shown = this.detail.as_mut().filter(|d| d.seen.id == id);
            if let Some(detail) = shown {
                let field = detail.field(Setting::LaunchArgs).clone();
                if result.is_ok() {
                    if read(&field, cx) == value {
                        set(&field, "", cx);
                    }
                } else if plain {
                    detail.secret_args = false;
                    field.update(cx, |f, cx| f.set_masked(false, cx));
                }
                if let Err(Refused::Notice(
                    notice @ Notice::Localized {
                        key: "dialogs.agentAssistant.secureStorageUnavailable",
                        ..
                    },
                )) = result
                {
                    detail.args_error = Some(notice);
                    this.error = None;
                    return;
                }
            }
            this.saved(result, cx);
        });
    }

    /// Goes on with `then` when the credential service has answered. It can wait for a password, so
    /// the page stays usable, and further changes of secret fields wait for the answer.
    fn when_stored(
        &mut self,
        told: runtime::Saved,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Result<(), Refused>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.storing = true;
        cx.notify();
        let window = self.window;
        cx.spawn(async move |this, cx| {
            let Ok(result) = told.await else {
                return;
            };
            let _ = window.update(cx, |_, window, cx| {
                this.update(cx, |this, cx| {
                    this.storing = false;
                    let stored = result.is_ok();
                    then(this, result, window, cx);
                    let waiting = std::mem::take(&mut this.waiting);
                    // After a refusal the same value would be refused again.
                    if stored && waiting {
                        this.commit(Setting::LaunchArgs, cx);
                        this.commit_environment(window, cx);
                    }
                    cx.notify();
                })
            });
        })
        .detach();
    }

    /// The lock beside the launch arguments. A stored secret is only cleared.
    pub(super) fn toggle_secret_args(&mut self, cx: &mut Context<Self>) {
        let Some(detail) = &mut self.detail else {
            return;
        };
        // Until it was read, a secret may have a value.
        let unread = detail.seen.launch_args_secret
            && cx
                .try_global::<Assistant>()
                .is_none_or(|a| !a.launch_args.contains_key(&detail.seen.id));
        if self.storing || unread || args_configured(&detail.seen, cx) {
            return;
        }
        let secret = !detail.secret_args;
        let was_secret = detail.seen.launch_args_secret;
        detail.secret_args = secret;
        detail.args_error = None;
        let field = detail.field(Setting::LaunchArgs).clone();
        field.update(cx, |f, cx| f.set_masked(secret, cx));
        let text = read(&field, cx);
        if secret && text.is_empty() {
            // Nothing to store until it is entered.
        } else if secret {
            self.store_args(text, true, cx);
        } else if was_secret {
            self.edit(
                |i| {
                    i.launch_args_secret = false;
                    Setting::LaunchArgs.write(i, text);
                },
                cx,
            );
        }
        cx.notify();
    }

    pub(super) fn clear_args(&mut self, cx: &mut Context<Self>) {
        if self.storing {
            return;
        }
        self.edit(
            |i| {
                i.launch_args_secret = false;
                i.launch_args = None;
            },
            cx,
        );
    }

    pub(super) fn set_enabled(
        &mut self,
        id: &str,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_all(window, cx);
        let result = runtime::edit_instance(id, |i| i.enabled = enabled, cx);
        self.saved(result, cx);
    }

    pub(super) fn set_accent(
        &mut self,
        color: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(detail) = &self.detail else {
            return;
        };
        let changed = detail.seen.accent_color != color;
        set(
            &detail.accent.clone(),
            color.as_deref().unwrap_or_default(),
            cx,
        );
        if changed {
            self.edit(|i| i.accent_color = color, cx);
        }
        self.accent_popover
            .update(cx, |popover, cx| popover.close(true, window, cx));
    }

    pub(super) fn commit_accent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(detail) = &self.detail else {
            return;
        };
        let raw = read(&detail.accent, cx);
        let color = store::accent(&raw);
        if color.is_none() && !raw.trim().is_empty() {
            let field = detail.accent.clone();
            let kept = detail.seen.accent_color.clone().unwrap_or_default();
            set(&field, &kept, cx);
        } else if color != detail.seen.accent_color {
            self.set_accent(color, window, cx);
        }
    }

    // Variables

    fn new_row(
        &mut self,
        entry: Option<&EnvEntry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> EnvRow {
        let id = self.next_row;
        self.next_row += 1;
        let initial = entry.map_or("", |e| e.name.as_str());
        let name = field(initial, "assistant.environmentName", true, cx);
        let value = field("", "assistant.environmentValue", true, cx);
        // Moving between the two fields of a row does not commit it.
        let blur = [(&name, &value), (&value, &name)].map(|(field, other)| {
            let other = other.focus_handle(cx);
            let left = field.downgrade();
            cx.on_blur(&field.focus_handle(cx), window, move |this, window, cx| {
                let _ = left.update(cx, |field, _| field.rest());
                if !other.is_focused(window) {
                    this.commit_environment(window, cx);
                }
            })
        });
        EnvRow {
            id,
            name,
            value,
            secret: false,
            configured: false,
            legacy_blob: false,
            stored: entry.is_some(),
            _blur: blur,
        }
    }

    /// Shows the saved variables, keeping the fields of those already shown.
    fn follow_rows(&mut self, instance: &Instance, window: &mut Window, cx: &mut Context<Self>) {
        let Some(detail) = &mut self.detail else {
            return;
        };
        let mut old = std::mem::take(&mut detail.rows);
        let secrets = cx
            .try_global::<Assistant>()
            .and_then(|a| a.secrets.get(&instance.id).cloned())
            .unwrap_or_default();
        let mut rows = Vec::new();
        for entry in &instance.environment {
            let known = old
                .iter()
                .position(|row| row.name.read(cx).text().trim() == entry.name);
            let mut row = match known {
                Some(index) => old.remove(index),
                None => self.new_row(Some(entry), window, cx),
            };
            row.secret = entry.secret;
            row.configured = entry.secret && may_be_stored(&secrets, &entry.name);
            row.legacy_blob = entry.legacy_blob;
            row.stored = true;
            set(&row.name, &entry.name, cx);
            set(&row.value, entry.value.as_deref().unwrap_or_default(), cx);
            row.value.update(cx, |f, cx| f.set_masked(entry.secret, cx));
            row.name
                .update(cx, |f, cx| f.set_disabled(row.configured, None, cx));
            rows.push(row);
        }
        if let Some(detail) = &mut self.detail {
            detail.rows = rows;
            detail.environment = instance.environment.clone();
        }
    }

    /// The answer of the credential service for rows with drafts, which `follow_rows` leaves alone.
    fn follow_secrets(&mut self, cx: &mut Context<Self>) {
        let Some(detail) = &mut self.detail else {
            return;
        };
        let secrets = cx
            .try_global::<Assistant>()
            .and_then(|a| a.secrets.get(&detail.seen.id).cloned())
            .unwrap_or_default();
        for row in &mut detail.rows {
            let name = row.name.read(cx).text().trim().to_owned();
            let saved = detail
                .environment
                .iter()
                .any(|e| e.secret && e.name == name);
            if row.secret && saved {
                row.configured = may_be_stored(&secrets, &name);
                row.name
                    .update(cx, |f, cx| f.set_disabled(row.configured, None, cx));
            }
        }
    }

    /// The variables on the page and the new values of the secret ones. A row
    /// that is still empty is left out.
    fn draft_environment(&self, cx: &App) -> (Vec<EnvEntry>, Values) {
        let mut entries = Vec::new();
        let mut values = Vec::new();
        for row in self.detail.iter().flat_map(|d| &d.rows) {
            let name = row.name.read(cx).text().trim().to_owned();
            let value = read(&row.value, cx);
            if name.is_empty() && value.is_empty() && !row.stored {
                continue;
            }
            if row.secret && !value.is_empty() {
                values.push((store::env_field(&name), value.clone()));
            }
            entries.push(EnvEntry {
                name,
                secret: row.secret,
                value: (!row.secret).then_some(value),
                legacy_blob: row.legacy_blob && row.secret,
            });
        }
        (entries, values)
    }

    fn rows_edited(&self, cx: &App) -> bool {
        let Some(detail) = &self.detail else {
            return false;
        };
        let (entries, values) = self.draft_environment(cx);
        !values.is_empty()
            || entries.len() != detail.rows.len()
            || !same_environment(&entries, &detail.environment)
    }

    pub(super) fn add_variable(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.new_row(None, window, cx);
        window.focus(&row.name.focus_handle(cx), cx);
        if let Some(detail) = &mut self.detail {
            detail.rows.push(row);
        }
        cx.notify();
    }

    pub(super) fn toggle_variable(
        &mut self,
        id: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self.detail.iter_mut().flat_map(|d| &mut d.rows);
        let Some(row) = rows.into_iter().find(|r| r.id == id && !r.configured) else {
            return;
        };
        row.secret = !row.secret;
        let secret = row.secret;
        row.value
            .clone()
            .update(cx, |f, cx| f.set_masked(secret, cx));
        self.commit_environment(window, cx);
        cx.notify();
    }

    pub(super) fn remove_variable(
        &mut self,
        id: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(detail) = &mut self.detail {
            detail.rows.retain(|row| row.id != id);
        }
        self.commit_environment(window, cx);
        cx.notify();
    }

    pub(super) fn commit_environment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(detail) = self.detail.as_ref().filter(|_| may_edit(cx)) else {
            return;
        };
        let (entries, values) = self.draft_environment(cx);
        let checked = store::check_environment(entries.iter().map(|e| e.name.as_str()));
        self.environment_error = checked
            .err()
            .map(|refused| refused.render(&cx.global::<Settings>().active.strings));
        cx.notify();
        if self.environment_error.is_some()
            || (values.is_empty() && same_environment(&entries, &detail.environment))
        {
            return;
        }
        if self.storing {
            self.waiting = true;
            return;
        }
        let id = detail.seen.id.clone();
        let shown = detail.environment.clone();
        let entered: Vec<String> = values.iter().map(|(field, _)| field.clone()).collect();
        let change = move |i: &mut Instance| {
            i.environment = own_changes(&shown, entries.clone(), &entered, &i.environment);
        };
        if !values.is_empty() {
            let told = runtime::store_values(&id, values.clone(), change, cx);
            self.when_stored(told, cx, move |this, result, window, cx| {
                if this.saved(result, cx) {
                    this.environment_stored(&id, &values, window, cx);
                }
            });
        } else if self.edit(change, cx)
            && let Some(saved) = instances(cx).into_iter().find(|i| i.id == id)
        {
            self.follow_rows(&saved, window, cx);
        }
    }

    /// The variables of this page were saved with the secret `values`. What was typed meanwhile is a
    /// draft on top of them.
    fn environment_stored(
        &mut self,
        id: &str,
        values: &Values,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(saved) = instances(cx).into_iter().find(|i| i.id == id) else {
            return;
        };
        let Some(detail) = self.detail.as_mut().filter(|d| d.seen.id == id) else {
            return;
        };
        detail.environment = saved.environment.clone();
        for row in &mut detail.rows {
            let name = row.name.read(cx).text().trim().to_owned();
            row.stored |= saved.environment.iter().any(|e| e.name == name);
            let entered = (store::env_field(&name), read(&row.value, cx));
            if row.secret && values.contains(&entered) {
                set(&row.value, "", cx);
            }
        }
        let (entries, values) = self.draft_environment(cx);
        if values.is_empty() && same_environment(&entries, &saved.environment) {
            self.follow_rows(&saved, window, cx);
        } else {
            self.follow_secrets(cx);
        }
    }

    // Models

    pub(super) fn set_hidden(&mut self, hidden: Vec<String>, cx: &mut Context<Self>) {
        self.edit(|i| i.hidden_models = hidden, cx);
    }

    pub(super) fn remove_model(&mut self, slug: &str, cx: &mut Context<Self>) {
        self.edit(|i| i.custom_models.retain(|(known, _)| known != slug), cx);
    }

    pub(super) fn open_model_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.adding_model = true;
        self.model_error = None;
        if let Some(detail) = &self.detail {
            window.focus(&detail.slug.focus_handle(cx), cx);
        }
        cx.notify();
    }

    pub(super) fn cancel_model(&mut self, cx: &mut Context<Self>) {
        self.adding_model = false;
        self.model_error = None;
        if let Some(detail) = &self.detail {
            for field in [detail.slug.clone(), detail.name.clone()] {
                set(&field, "", cx);
            }
        }
        cx.notify();
    }

    /// `listed`: the ids of the models already shown.
    pub(super) fn add_model(&mut self, listed: &[String], cx: &mut Context<Self>) {
        let Some(detail) = &self.detail else {
            return;
        };
        let slug = detail.slug.read(cx).text().trim().to_owned();
        let name = detail.name.read(cx).text().trim().to_owned();
        self.model_error = if slug.is_empty() {
            Some("assistant.customModelRequired")
        } else if slug.encode_utf16().count() > 128 {
            Some("assistant.customModelTooLong")
        } else if listed.contains(&slug) {
            Some("assistant.customModelDuplicate")
        } else {
            None
        };
        cx.notify();
        let name = (!name.is_empty()).then_some(name);
        if self.model_error.is_none() && self.edit(|i| i.custom_models.push((slug, name)), cx) {
            self.cancel_model(cx);
        }
    }

    // Dialogs

    fn open_modal(
        &mut self,
        kind: Kind,
        focus: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = window.focused(cx);
        let surface = cx.focus_handle();
        match &kind {
            Kind::Add(_) => window.focus(&focus, cx),
            Kind::Remove { .. } => window.focus(&surface, cx),
        }
        self.modal = Some(Modal {
            kind,
            focus: surface,
            previous,
        });
        cx.notify();
    }

    pub(super) fn close_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(modal) = self.modal.take()
            && let Some(previous) = modal.previous
        {
            window.focus(&previous, cx);
        }
        cx.notify();
    }

    pub(super) fn confirm_remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(detail) = &self.detail else {
            return;
        };
        let kind = Kind::Remove {
            id: detail.seen.id.clone(),
            name: detail.seen.label(),
            reset: detail.seen.is_default_slot(),
            selected: None,
        };
        let focus = cx.focus_handle();
        self.open_modal(kind, focus, window, cx);
    }

    pub(super) fn remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Modal {
            kind: Kind::Remove { id, .. },
            ..
        }) = &self.modal
        else {
            return;
        };
        let id = id.clone();
        self.close_modal(window, cx);
        // Its drafts go with it.
        self.detail = None;
        let result = runtime::remove_instance(&id, cx);
        self.saved(result, cx);
        self.sync(window, cx);
    }

    pub(super) fn open_add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_all(window, cx);
        let fields: Vec<_> = Setting::ALL
            .into_iter()
            .map(|setting| {
                let mono = setting != Setting::DisplayName;
                field("", setting.label(Driver::Codex), mono, cx)
            })
            .collect();
        let name = cx.observe(&fields[Setting::DisplayName as usize], |this, _, cx| {
            this.derive_id(false, cx);
        });
        let form = AddForm {
            driver: Driver::Codex,
            accent: None,
            fields,
            id: field("", "assistant.instanceId", true, cx),
            derived: String::new(),
            secret_args: false,
            attempted: false,
            drivers: std::array::from_fn(|_| cx.focus_handle()),
            _name: name,
        };
        let focus = form.drivers[0].clone();
        self.open_modal(Kind::Add(form), focus, window, cx);
        self.derive_id(true, cx);
    }

    pub(super) fn add_form(&mut self) -> Option<&mut AddForm> {
        match &mut self.modal.as_mut()?.kind {
            Kind::Add(form) => Some(form),
            Kind::Remove { .. } => None,
        }
    }

    /// The id follows the name until the user writes another one. `force`: a
    /// new driver starts over.
    fn derive_id(&mut self, force: bool, cx: &mut Context<Self>) {
        let used: Vec<String> = instances(cx).into_iter().map(|i| i.id).collect();
        let Some(form) = self.add_form() else {
            return;
        };
        if !force && form.id.read(cx).text() != form.derived {
            return;
        }
        let name = read(form.field(Setting::DisplayName), cx);
        form.derived = store::available_id(form.driver, &name, &used);
        set(&form.id, &form.derived, cx);
        cx.notify();
    }

    pub(super) fn set_driver(
        &mut self,
        driver: Driver,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(form) = self.add_form() else {
            return;
        };
        let index = Driver::ALL.iter().position(|d| *d == driver).unwrap_or(0);
        window.focus(&form.drivers[index], cx);
        if form.driver != driver {
            form.driver = driver;
            form.attempted = false;
            // The home field is named after the driver's own variable.
            let old = form.field(Setting::HomePath).clone();
            let home = field(&read(&old, cx), Setting::HomePath.label(driver), true, cx);
            form.fields[Setting::HomePath as usize] = home;
            self.derive_id(true, cx);
        }
        cx.notify();
    }

    pub(super) fn toggle_new_secret_args(&mut self, cx: &mut Context<Self>) {
        if let Some(form) = self.add_form() {
            form.secret_args = !form.secret_args;
            let secret = form.secret_args;
            form.field(Setting::LaunchArgs)
                .clone()
                .update(cx, |f, cx| f.set_masked(secret, cx));
            cx.notify();
        }
    }

    pub(super) fn new_id_is_valid(form: &AddForm, cx: &App) -> bool {
        let id = form.id.read(cx).text().trim();
        store::valid_id(id) && !instances(cx).iter().any(|i| i.id == id)
    }

    pub(super) fn submit_add(&mut self, cx: &mut Context<Self>) {
        if self.storing || !may_edit(cx) {
            return;
        }
        self.error = None;
        let Some(form) = self.add_form() else {
            return;
        };
        form.attempted = true;
        cx.notify();
        // An IME preedit is provisional: nothing is saved before it is committed.
        let composing = [&form.id]
            .into_iter()
            .chain(&form.fields)
            .any(|field| field.read(cx).is_composing());
        if composing || !Self::new_id_is_valid(form, cx) {
            return;
        }
        let id = form.id.read(cx).text().trim().to_owned();
        let mut instance = Instance::slot(form.driver, &id);
        instance.accent_color = form.accent.clone();
        let mut values = Vec::new();
        for setting in Setting::ALL {
            let text = setting
                .saved(form.field(setting).read(cx).text())
                .to_owned();
            if text.is_empty() || !setting.applies(form.driver) {
                continue;
            }
            if setting == Setting::LaunchArgs && form.secret_args {
                instance.launch_args_secret = true;
                values.push((LAUNCH_ARGS.to_owned(), text));
            } else {
                setting.write(&mut instance, text);
            }
        }
        let told = runtime::add_instance(instance, values, cx);
        self.when_stored(told, cx, move |this, result, window, cx| {
            // The user may have closed the form meanwhile.
            let open = this
                .add_form()
                .is_some_and(|form| form.id.read(cx).text().trim() == id);
            if this.saved(result, cx) && open {
                this.close_modal(window, cx);
                this.select(id, window, cx);
            }
        });
    }
}

/// An absent plain value and an empty one are the same on the page.
fn same_variable(left: &EnvEntry, right: &EnvEntry) -> bool {
    left.name == right.name
        && left.secret == right.secret
        && left.value.as_deref().unwrap_or_default() == right.value.as_deref().unwrap_or_default()
}

fn same_environment(left: &[EnvEntry], right: &[EnvEntry]) -> bool {
    left.len() == right.len() && left.iter().zip(right).all(|(l, r)| same_variable(l, r))
}

/// The `saved` variables with what this page changed since it showed `shown`:
/// another page may have saved its own changes meanwhile. `entered`: the
/// credential fields that get a new value.
fn own_changes(
    shown: &[EnvEntry],
    drafts: Vec<EnvEntry>,
    entered: &[String],
    saved: &[EnvEntry],
) -> Vec<EnvEntry> {
    let named = |list: &[EnvEntry], name: &str| list.iter().any(|e| e.name == name);
    let others: Vec<EnvEntry> = saved
        .iter()
        .filter(|e| !named(shown, &e.name) && !named(&drafts, &e.name))
        .cloned()
        .collect();
    drafts
        .into_iter()
        .filter_map(|draft| {
            let kept = shown.iter().any(|e| same_variable(e, &draft))
                && !entered.contains(&store::env_field(&draft.name));
            if kept {
                saved.iter().find(|e| e.name == draft.name).cloned()
            } else {
                Some(draft)
            }
        })
        .chain(others)
        .collect()
}
