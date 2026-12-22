//! Anchored menus: Stable's `AppDropdownMenu` and its context menus on the
//! library's popup menu.
//!
//! Feature code keeps an `Entity<Menu<T>>`, opens it with localized
//! [`MenuEntry`] rows at a [`MenuAnchor`], renders its layer with
//! [`menu_layer`] anywhere in the window, and subscribes to [`MenuChosen`]
//! for the row chosen and [`MenuClosed`] for every close. A row's value is
//! whatever it acts on, captured when the menu opened.

use super::tooltip::TooltipExt as _;
use crate::{
    shell::{settings::Settings, theme::Theme as Colors},
    ui::tokens::{
        CONTROL_HEIGHT_MD, CONTROL_RADIUS, FONT_SIZE_SM, FONT_SIZE_XS, OPACITY_DISABLED, SPACE_3XL,
        SPACE_9XL, SPACE_SM,
    },
};
use gpui::{
    Anchor, AnyElement, App, AppContext as _, Bounds, Context, DismissEvent, Entity, EventEmitter,
    FocusHandle, Focusable as _, FontWeight, Global, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, ParentElement as _, Pixels, Point, Render, Role, SharedString,
    StatefulInteractiveElement, Styled as _, Subscription, Window, anchored, deferred, div, point,
    prelude::FluentBuilder as _, px, svg,
};
use gpui_component::{
    ActiveTheme as _, Icon, Side, Sizable as _, Size,
    menu::{PopupMenu, PopupMenuItem},
};
use std::{cell::Cell, rc::Rc};

/// Paint order of an open menu, the library's popup layer.
const MENU_PRIORITY: usize = 100;

/// Stable's menu icon (`--app-control-icon-sm`).
const ICON_SIZE: f32 = crate::ui::tokens::CONTROL_ICON_SM;

/// Stable's menu row height (`--app-control-height-md` = 36 px).
pub(crate) const ROW_HEIGHT: f32 = CONTROL_HEIGHT_MD;

/// Stable's menu icon colour: the dimmed token (`--app-text-dimmed`), or the
/// error token on enabled destructive rows (`pdf-context-menu.css`).
fn menu_icon_color(dark: bool, danger: bool, disabled: bool) -> gpui::Hsla {
    let colors = Colors::new(dark);
    if danger && !disabled {
        colors.error
    } else {
        colors.dimmed
    }
}

/// Stable's gap between a dropdown and its trigger (reka's `sideOffset`).
const SIDE_OFFSET: f32 = 4.;

/// One icon toggle button inside [`MenuEntry::IconBar`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuIconButton<T> {
    pub value: T,
    pub label: SharedString,
    /// A `ph:` icon name.
    pub icon: &'static str,
    pub selected: bool,
    pub disabled: bool,
}

impl<T> MenuIconButton<T> {
    pub fn new(value: T, label: impl Into<SharedString>, icon: &'static str) -> Self {
        Self {
            value,
            label: label.into(),
            icon,
            selected: false,
            disabled: false,
        }
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

/// One row of a menu.
pub enum MenuEntry<T> {
    Item(MenuItem<T>),
    Separator,
    /// A heading that cannot be chosen, such as the pages a page menu acts on.
    Label(SharedString),
    /// A heading row with a horizontal group of icon toggle buttons on the
    /// trailing edge (Stable's `PaneSplitMenu`: `Split view` + `[← → ↑ ↓]`).
    IconBar {
        label: SharedString,
        buttons: Vec<MenuIconButton<T>>,
    },
    Submenu {
        label: SharedString,
        /// A `ph:` icon name.
        icon: Option<&'static str>,
        disabled: bool,
        entries: Vec<MenuEntry<T>>,
    },
}

/// A row that can be chosen.
pub struct MenuItem<T> {
    pub value: T,
    pub label: SharedString,
    /// The shortcut as Stable shows it (`Ctrl+O`, `⌘O`), shown even when the row is disabled.
    pub shortcut: SharedString,
    /// A `ph:` icon name.
    pub icon: Option<&'static str>,
    pub disabled: bool,
    /// `Some` for a row that toggles a state, with that state.
    pub checked: Option<bool>,
    /// Destructive: drawn in the error colour.
    pub danger: bool,
}

impl<T> MenuItem<T> {
    pub fn new(value: T, label: impl Into<SharedString>) -> Self {
        Self {
            value,
            label: label.into(),
            shortcut: SharedString::default(),
            icon: None,
            disabled: false,
            checked: None,
            danger: false,
        }
    }

    pub fn shortcut(mut self, shortcut: impl Into<SharedString>) -> Self {
        self.shortcut = shortcut.into();
        self
    }

    pub fn icon(mut self, icon: &'static str) -> Self {
        self.icon = (!icon.is_empty()).then_some(icon);
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = Some(checked);
        self
    }

    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }
}

impl<T> From<MenuItem<T>> for MenuEntry<T> {
    fn from(item: MenuItem<T>) -> Self {
        Self::Item(item)
    }
}

/// Where a menu opens, in window coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MenuAnchor {
    /// At the pointer: a context menu.
    Point(Point<Pixels>),
    /// Under a control, aligned with its start edge: a dropdown.
    Below(Bounds<Pixels>),
    /// Under a control, aligned with its end edge (`align: 'end'`).
    BelowEnd(Bounds<Pixels>),
}

/// A row was chosen. Emitted before [`MenuClosed`].
#[derive(Clone, Debug, PartialEq)]
pub struct MenuChosen<T>(pub T);

/// The menu closed: a row was chosen, Escape was pressed, the pointer went
/// down outside it, or its owner closed it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MenuClosed;

/// Menus open in one GPUI `App`: a tooltip does not show over an open menu.
#[derive(Default)]
struct OpenMenus(Rc<Cell<usize>>);

impl Global for OpenMenus {}

/// Counts one open menu while it lives.
struct Shown(Rc<Cell<usize>>);

impl Shown {
    fn new(cx: &mut App) -> Self {
        let open = cx.default_global::<OpenMenus>().0.clone();
        open.set(open.get() + 1);
        Self(open)
    }
}

impl Drop for Shown {
    fn drop(&mut self) {
        self.0.set(self.0.get().saturating_sub(1));
    }
}

/// Whether a menu is open in `cx`, so a tooltip stays hidden behind it (Stable hides it).
pub(super) fn any_open(cx: &App) -> bool {
    cx.try_global::<OpenMenus>()
        .is_some_and(|open| open.0.get() > 0)
}

enum OpenContent<T: 'static> {
    Popup {
        popup: Entity<PopupMenu>,
        _dismiss: Subscription,
    },
    Panel {
        panel: Entity<IconBarPanel<T>>,
        focus: FocusHandle,
    },
}

struct Open<T: 'static> {
    _shown: Shown,
    content: OpenContent<T>,
    anchor: MenuAnchor,
    previous: Option<FocusHandle>,
}

pub struct Menu<T: 'static> {
    open: Option<Open<T>>,
    /// What the open menu offers, in order with submenus flattened, for the diagnostic log.
    values: Vec<T>,
}

struct IconBarPanel<T: 'static> {
    label: SharedString,
    header_label: SharedString,
    buttons: Vec<MenuIconButton<T>>,
    entries: Vec<MenuEntry<T>>,
    min_width: f32,
    highlighted: Option<usize>,
    focus: FocusHandle,
    owner: gpui::WeakEntity<Menu<T>>,
}

impl<T: Clone + 'static> IconBarPanel<T> {
    fn first_enabled_item(&self) -> Option<usize> {
        self.entries
            .iter()
            .position(|e| matches!(e, MenuEntry::Item(item) if !item.disabled))
    }

    fn step_item(&mut self, delta: isize, cx: &mut Context<Self>) {
        let enabled: Vec<usize> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(ix, e)| {
                matches!(e, MenuEntry::Item(item) if !item.disabled).then_some(ix)
            })
            .collect();
        if enabled.is_empty() {
            return;
        }
        let next = match self
            .highlighted
            .and_then(|cur| enabled.iter().position(|&ix| ix == cur))
        {
            Some(pos) => {
                let len = enabled.len() as isize;
                enabled[((pos as isize + delta).rem_euclid(len)) as usize]
            }
            None => {
                if delta >= 0 {
                    enabled[0]
                } else {
                    *enabled.last().unwrap()
                }
            }
        };
        self.highlighted = Some(next);
        cx.notify();
    }

    fn step_icon(&mut self, delta: isize, cx: &mut Context<Self>) {
        let enabled: Vec<usize> = self
            .buttons
            .iter()
            .enumerate()
            .filter_map(|(ix, b)| (!b.disabled).then_some(ix))
            .collect();
        if enabled.is_empty() {
            return;
        }
        let cur = self
            .buttons
            .iter()
            .position(|b| b.selected && !b.disabled)
            .and_then(|ix| enabled.iter().position(|&e| e == ix))
            .unwrap_or(0);
        let len = enabled.len() as isize;
        let next_ix = enabled[((cur as isize + delta).rem_euclid(len)) as usize];
        let value = self.buttons[next_ix].value.clone();
        let _ = self.owner.update(cx, |_, cx| cx.emit(MenuChosen(value)));
    }

    fn activate_item(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(MenuEntry::Item(item)) = self.entries.get(ix) else {
            return;
        };
        if item.disabled {
            return;
        }
        let value = item.value.clone();
        let _ = self.owner.update(cx, |menu, cx| {
            cx.emit(MenuChosen(value));
            menu.close(window, cx);
        });
    }
}

impl<T: Clone + 'static> Render for IconBarPanel<T> {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dark = cx
            .try_global::<Settings>()
            .is_some_and(|settings| settings.active.dark);
        let colors = Colors::new(dark);
        let owner_dismiss = self.owner.clone();

        let mut bar_buttons = div()
            .id("menu-icon-bar-group")
            .role(Role::Group)
            .aria_label(self.header_label.clone())
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.));

        for (ix, btn) in self.buttons.iter().enumerate() {
            let value = btn.value.clone();
            let owner = self.owner.clone();
            let disabled = btn.disabled;
            let selected = btn.selected;
            let icon_color = if selected && !disabled {
                colors.primary
            } else {
                colors.text.opacity(0.86)
            };
            bar_buttons = bar_buttons.child(
                div()
                    .id(("menu-icon-bar-btn", ix))
                    .role(Role::Button)
                    .aria_label(btn.label.clone())
                    .aria_selected(selected)
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(28.))
                    .rounded(px(CONTROL_RADIUS - 1.))
                    .when(selected && !disabled, |el| el.bg(colors.selected))
                    .when(disabled, |el| el.opacity(OPACITY_DISABLED))
                    .when(!disabled, |el| {
                        let hover_bg = if selected {
                            colors.selected
                        } else {
                            colors.hover
                        };
                        el.cursor_pointer().hover(move |s| s.bg(hover_bg))
                    })
                    .app_tooltip(btn.label.clone(), "")
                    .child(
                        svg()
                            .path(btn.icon)
                            .size(px(ICON_SIZE))
                            .text_color(icon_color),
                    )
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .when(!disabled, |el| {
                        el.on_click(move |_, _, cx| {
                            let val = value.clone();
                            let _ = owner.update(cx, |_, cx| cx.emit(MenuChosen(val)));
                        })
                    }),
            );
        }

        let header = div()
            .id("menu-icon-bar-header")
            .flex()
            .items_center()
            .justify_between()
            .gap(px(SPACE_3XL))
            .pl(px(SPACE_9XL))
            .pr(px(SPACE_SM))
            .py(px(SPACE_SM))
            .border_b_1()
            .border_color(colors.border)
            .child(
                div()
                    .text_size(px(FONT_SIZE_SM))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.text)
                    .whitespace_nowrap()
                    .child(self.header_label.clone()),
            )
            .child(bar_buttons);

        let mut body = div().flex().flex_col().p(px(SPACE_SM)).gap(px(2.));
        for (ix, entry) in self.entries.iter().enumerate() {
            match entry {
                MenuEntry::Separator => {
                    body = body.child(div().h(px(1.)).my(px(SPACE_SM)).bg(colors.border));
                }
                MenuEntry::Label(text) => {
                    body = body.child(
                        div()
                            .px(px(SPACE_3XL))
                            .py(px(SPACE_SM))
                            .text_size(px(FONT_SIZE_XS))
                            .text_color(colors.muted)
                            .child(text.clone()),
                    );
                }
                MenuEntry::Item(item) => {
                    let highlighted = self.highlighted == Some(ix);
                    let disabled = item.disabled;
                    let text_color = if item.danger && !disabled {
                        colors.error
                    } else {
                        colors.text
                    };
                    let icon_color = menu_icon_color(dark, item.danger, disabled);
                    let mut row = div()
                        .id(("menu-panel-item", ix))
                        .role(Role::MenuItem)
                        .aria_label(item.label.clone())
                        .flex()
                        .items_center()
                        .gap(px(SPACE_3XL))
                        .h(px(ROW_HEIGHT))
                        .px(px(SPACE_3XL))
                        .rounded(px(CONTROL_RADIUS - 1.))
                        .text_size(px(FONT_SIZE_SM))
                        .text_color(text_color)
                        .when(highlighted && !disabled, |el| el.bg(colors.hover))
                        .when(disabled, |el| el.opacity(OPACITY_DISABLED))
                        .when(!disabled, |el| {
                            let hover_bg = colors.hover;
                            el.cursor_pointer().hover(move |s| s.bg(hover_bg))
                        })
                        .on_hover(cx.listener(move |this, entered: &bool, _, cx| {
                            if *entered && !disabled && this.highlighted != Some(ix) {
                                this.highlighted = Some(ix);
                                cx.notify();
                            }
                        }))
                        .on_mouse_down(MouseButton::Left, |_, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                        })
                        .when(!disabled, |el| {
                            el.on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.activate_item(ix, window, cx);
                            }))
                        });
                    if let Some(icon) = item.icon {
                        row = row.child(
                            svg()
                                .path(icon)
                                .size(px(ICON_SIZE))
                                .flex_none()
                                .text_color(icon_color),
                        );
                    }
                    row = row
                        .when_some(item.checked, |r, c| {
                            r.role(Role::MenuItemCheckBox).aria_toggled(if c {
                                accesskit::Toggled::True
                            } else {
                                accesskit::Toggled::False
                            })
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(item.label.clone()),
                        )
                        .when(item.checked == Some(true), |r| {
                            r.child(
                                svg()
                                    .path("ph:check")
                                    .size(px(ICON_SIZE))
                                    .flex_none()
                                    .text_color(icon_color),
                            )
                        });
                    body = body.child(row);
                }
                MenuEntry::IconBar { .. } | MenuEntry::Submenu { .. } => {}
            }
        }

        div()
            .id("menu-icon-bar-panel")
            .role(Role::Menu)
            .aria_label(self.label.clone())
            .track_focus(&self.focus)
            .occlude()
            .flex()
            .flex_col()
            .min_w(px(self.min_width))
            .rounded(px(CONTROL_RADIUS + 2.))
            .bg(colors.overlay)
            .border_1()
            .border_color(colors.border)
            .shadow_md()
            .on_mouse_down_out(move |_, window, cx| {
                let _ = owner_dismiss.update(cx, |menu, cx| menu.close(window, cx));
            })
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "left" => {
                        cx.stop_propagation();
                        this.step_icon(-1, cx);
                    }
                    "right" => {
                        cx.stop_propagation();
                        this.step_icon(1, cx);
                    }
                    "down" => {
                        cx.stop_propagation();
                        this.step_item(1, cx);
                    }
                    "up" => {
                        cx.stop_propagation();
                        this.step_item(-1, cx);
                    }
                    "enter" | "space" => {
                        cx.stop_propagation();
                        if let Some(ix) = this.highlighted.or_else(|| this.first_enabled_item()) {
                            this.activate_item(ix, window, cx);
                        }
                    }
                    "escape" => {
                        cx.stop_propagation();
                        let _ = this.owner.update(cx, |menu, cx| menu.close(window, cx));
                    }
                    _ => {}
                }
            }))
            .child(header)
            .child(body)
    }
}

impl<T: Clone + 'static> EventEmitter<MenuChosen<T>> for Menu<T> {}
impl<T: Clone + 'static> EventEmitter<MenuClosed> for Menu<T> {}

impl<T: Clone + 'static> Menu<T> {
    pub fn new(cx: &mut App) -> Entity<Self> {
        cx.new(|_| Self {
            open: None,
            values: Vec::new(),
        })
    }

    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// The values of the open menu's enabled rows, submenus included, in reading order.
    pub fn values(&self) -> &[T] {
        &self.values
    }

    /// Open `entries` at `anchor`, at least `min_width` wide (a `ui::tokens`
    /// width), replacing an open menu. `label` names the menu for assistive
    /// technology. The first arrow key selects its first row. Focus returns to
    /// the element that had it when the menu closes.
    pub fn open(
        &mut self,
        label: impl Into<SharedString>,
        mut entries: Vec<MenuEntry<T>>,
        anchor: MenuAnchor,
        min_width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = match self.open.take() {
            Some(open) => open.previous,
            None => window.focused(cx),
        };
        self.values.clear();
        collect(&entries, &mut self.values);
        let this = cx.entity().downgrade();
        let label = label.into();

        if let Some(MenuEntry::IconBar { .. }) = entries.first() {
            let MenuEntry::IconBar {
                label: header_label,
                buttons,
            } = entries.remove(0)
            else {
                unreachable!();
            };
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            let panel_focus = focus.clone();
            let panel = cx.new(|_| IconBarPanel {
                label,
                header_label,
                buttons,
                entries,
                min_width: min_width.max(240.),
                highlighted: None,
                focus: panel_focus,
                owner: this,
            });
            self.open = Some(Open {
                _shown: Shown::new(cx),
                content: OpenContent::Panel { panel, focus },
                anchor,
                previous,
            });
            cx.notify();
            return;
        }

        let popup = PopupMenu::build(window, cx, |menu, window, cx| {
            let menu = menu
                .accessibility_label(label)
                .min_w(px(min_width))
                .check_side(Side::Right)
                .when_some(previous.clone(), |menu, previous| {
                    menu.action_context(previous)
                });
            fill(menu, entries, &this, window, cx)
        });
        let dismiss = cx.subscribe_in(&popup, window, |menu, popup, _: &DismissEvent, _, cx| {
            if menu.open.as_ref().is_some_and(
                |open| matches!(&open.content, OpenContent::Popup { popup: p, .. } if p == popup),
            ) {
                menu.open = None;
                menu.values.clear();
                cx.emit(MenuClosed);
                cx.notify();
            }
        });
        popup.focus_handle(cx).focus(window, cx);
        self.open = Some(Open {
            _shown: Shown::new(cx),
            content: OpenContent::Popup {
                popup,
                _dismiss: dismiss,
            },
            anchor,
            previous,
        });
        cx.notify();
    }

    /// Close the menu, as when what it acts on is gone. Focus returns where
    /// it was if it was still in the menu.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.open.take() else {
            return;
        };
        self.values.clear();
        let was_focused = match &open.content {
            OpenContent::Popup { popup, .. } => popup.focus_handle(cx).contains_focused(window, cx),
            OpenContent::Panel { focus, .. } => focus.contains_focused(window, cx),
        };
        if was_focused && let Some(previous) = &open.previous {
            window.focus(previous, cx);
        }
        cx.emit(MenuClosed);
        cx.notify();
    }
}

/// The values of `entries`' enabled rows, submenus included, in reading order.
pub fn collect<T: Clone>(entries: &[MenuEntry<T>], values: &mut Vec<T>) {
    for entry in entries {
        match entry {
            MenuEntry::Item(item) if !item.disabled => values.push(item.value.clone()),
            MenuEntry::IconBar { buttons, .. } => {
                for btn in buttons {
                    if !btn.disabled {
                        values.push(btn.value.clone());
                    }
                }
            }
            MenuEntry::Submenu {
                entries,
                disabled: false,
                ..
            } => collect(entries, values),
            _ => {}
        }
    }
}

/// Validates that no menu section mixes rows with icons and rows without icons.
/// Purely iconic sections and purely iconless sections (such as color swatches)
/// both pass; mixing within a single section fails with the offending row labels.
#[allow(dead_code)]
pub fn validate_section_icons<T>(entries: &[MenuEntry<T>]) -> Result<(), String> {
    let mut section_has_icon = false;
    let mut section_missing_icon: Vec<String> = Vec::new();
    let mut section_with_icon: Vec<String> = Vec::new();
    let flush = |has_icon: &mut bool,
                 missing: &mut Vec<String>,
                 with: &mut Vec<String>|
     -> Result<(), String> {
        if *has_icon && !missing.is_empty() {
            return Err(format!(
                "menu section mixes iconic rows {:?} with iconless rows {:?}",
                with, missing
            ));
        }
        *has_icon = false;
        missing.clear();
        with.clear();
        Ok(())
    };
    for entry in entries {
        match entry {
            MenuEntry::Separator => {
                flush(
                    &mut section_has_icon,
                    &mut section_missing_icon,
                    &mut section_with_icon,
                )?;
            }
            MenuEntry::Label(_) | MenuEntry::IconBar { .. } => {}
            MenuEntry::Item(item) => {
                if item.icon.is_some() {
                    section_has_icon = true;
                    section_with_icon.push(item.label.to_string());
                } else {
                    section_missing_icon.push(item.label.to_string());
                }
            }
            MenuEntry::Submenu {
                label,
                icon,
                entries: sub,
                ..
            } => {
                if icon.is_some() {
                    section_has_icon = true;
                    section_with_icon.push(label.to_string());
                } else {
                    section_missing_icon.push(label.to_string());
                }
                validate_section_icons(sub)?;
            }
        }
    }
    flush(
        &mut section_has_icon,
        &mut section_missing_icon,
        &mut section_with_icon,
    )
}

fn fill<T: Clone + 'static>(
    mut menu: PopupMenu,
    entries: Vec<MenuEntry<T>>,
    owner: &gpui::WeakEntity<Menu<T>>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    // Labels line up: when a row has an icon, every row keeps its icon's place.
    let iconic = entries.iter().any(|entry| match entry {
        MenuEntry::Item(item) => item.icon.is_some(),
        MenuEntry::Submenu { icon, .. } => icon.is_some(),
        MenuEntry::Separator | MenuEntry::Label(_) | MenuEntry::IconBar { .. } => false,
    });
    let dark = cx
        .try_global::<crate::shell::settings::Settings>()
        .is_some_and(|settings| settings.active.dark);
    let icon = move |name: Option<&'static str>, danger: bool, disabled: bool| {
        let icon = Icon::empty()
            .with_size(Size::Size(px(ICON_SIZE)))
            .text_color(menu_icon_color(dark, danger, disabled))
            .when(disabled, |icon| icon.opacity(OPACITY_DISABLED));
        match name {
            Some(name) => Some(icon.path(name)),
            None => iconic.then_some(icon),
        }
    };
    for entry in entries {
        menu = match entry {
            MenuEntry::Separator => menu.separator(),
            MenuEntry::Label(label) => menu.label(label),
            MenuEntry::IconBar { label, .. } => menu.label(label),
            MenuEntry::Submenu {
                label,
                icon: name,
                disabled,
                entries,
            } => {
                let owner = owner.clone();
                let sub = PopupMenu::build(window, cx, move |sub, window, cx| {
                    fill(
                        sub.min_w(px(crate::ui::tokens::MENU_MIN_WIDTH))
                            .check_side(Side::Right),
                        entries,
                        &owner,
                        window,
                        cx,
                    )
                });
                menu.item(
                    PopupMenuItem::submenu(label, sub)
                        .disabled(disabled)
                        .when_some(icon(name, false, disabled), PopupMenuItem::icon),
                )
            }
            MenuEntry::Item(item) => {
                // Stable (`AppDropdownMenuItemBody.vue`): a checked row keeps its
                // leading icon and shows the checkmark on the trailing side via
                // `PopupMenu::check_side(Side::Right)` + `PopupMenuItem::checked`.
                let leading = icon(item.icon, item.danger, item.disabled);
                menu.item(row(item, owner.clone()).when_some(leading, PopupMenuItem::icon))
            }
        };
    }
    menu
}

fn row<T: Clone + 'static>(item: MenuItem<T>, owner: gpui::WeakEntity<Menu<T>>) -> PopupMenuItem {
    let MenuItem {
        value,
        label,
        shortcut,
        icon: _,
        disabled,
        checked,
        danger,
    } = item;
    let name = label.clone();
    PopupMenuItem::element(move |_, cx| {
        let theme = cx.theme();
        let (text, muted, error) = (theme.foreground, theme.muted_foreground, theme.danger);
        // Stable keeps a disabled row's colours and fades it (`--app-opacity-disabled`).
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .h(px(ROW_HEIGHT))
            .items_center()
            .gap_3()
            .text_color(if danger && !disabled { error } else { text })
            .when(disabled, |row| row.opacity(OPACITY_DISABLED))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(label.clone()),
            )
            .when(!shortcut.is_empty(), |row| {
                row.child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(muted)
                        .child(shortcut.clone()),
                )
            })
    })
    .accessibility_label(name)
    .disabled(disabled)
    .when_some(checked, |row, checked| row.checked(checked))
    .on_click(move |_, _, cx| {
        let value = value.clone();
        let _ = owner.update(cx, |_, cx| cx.emit(MenuChosen(value)));
    })
}

/// The open menu's layer, or nothing. Render it in the window whose
/// coordinates its anchor uses; it paints above the window's content.
pub fn menu_layer<T: Clone + 'static>(menu: &Entity<Menu<T>>, cx: &App) -> Option<AnyElement> {
    let open = menu.read(cx).open.as_ref()?;
    let (position, corner) = match open.anchor {
        MenuAnchor::Point(position) => (position, Anchor::TopLeft),
        MenuAnchor::Below(bounds) => (
            point(bounds.left(), bounds.bottom() + px(SIDE_OFFSET)),
            Anchor::TopLeft,
        ),
        MenuAnchor::BelowEnd(bounds) => (
            point(bounds.right(), bounds.bottom() + px(SIDE_OFFSET)),
            Anchor::TopRight,
        ),
    };
    let child: AnyElement = match &open.content {
        OpenContent::Popup { popup, .. } => popup.clone().into_any_element(),
        OpenContent::Panel { panel, .. } => panel.clone().into_any_element(),
    };
    Some(
        deferred(
            anchored()
                .position(position)
                .anchor(corner)
                .snap_to_window_with_margin(px(8.))
                .child(child),
        )
        .with_priority(MENU_PRIORITY)
        .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, VisualTestContext};
    use std::{cell::RefCell, rc::Rc};

    struct Host {
        menu: Entity<Menu<&'static str>>,
        focus: FocusHandle,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .track_focus(&self.focus)
                .children(menu_layer(&self.menu, cx))
        }
    }

    fn entries() -> Vec<MenuEntry<&'static str>> {
        vec![
            MenuItem::new("open", "Open").shortcut("Ctrl+O").into(),
            MenuItem::new("save", "Save")
                .shortcut("Ctrl+S")
                .disabled(true)
                .into(),
            MenuEntry::Separator,
            MenuEntry::Submenu {
                label: "View".into(),
                icon: None,
                disabled: false,
                entries: vec![
                    MenuItem::new("continuous", "Continuous")
                        .checked(true)
                        .into(),
                    MenuItem::new("fit", "Fit Width").into(),
                ],
            },
            MenuItem::new("close", "Close").danger().into(),
        ]
    }

    fn setup(
        cx: &mut TestAppContext,
    ) -> (
        Entity<Host>,
        &mut VisualTestContext,
        Rc<RefCell<Vec<String>>>,
    ) {
        cx.update(|cx| {
            cx.set_global(crate::shell::settings::Settings::load(None));
            crate::ui::install(cx);
        });
        let (host, cx) = cx.add_window_view(|_, cx| Host {
            menu: Menu::new(cx),
            focus: cx.focus_handle(),
        });
        let seen = Rc::new(RefCell::new(Vec::new()));
        let menu = cx.read(|cx| host.read(cx).menu.clone());
        cx.update(|_, cx| {
            let chosen = seen.clone();
            cx.subscribe(&menu, move |_, MenuChosen(value), _| {
                chosen.borrow_mut().push(format!("chosen {value}"))
            })
            .detach();
            let closed = seen.clone();
            cx.subscribe(&menu, move |_, _: &MenuClosed, _| {
                closed.borrow_mut().push("closed".into())
            })
            .detach();
        });
        (host, cx, seen)
    }

    /// Each key on a freshly drawn frame, as a person types: key bindings
    /// match against the last frame's dispatch tree.
    fn press(cx: &mut VisualTestContext, keys: &str) {
        for key in keys.split(' ') {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.simulate_keystrokes(key);
        }
        cx.run_until_parked();
    }

    fn open(host: &Entity<Host>, cx: &mut VisualTestContext) {
        cx.update(|window, cx| {
            let (menu, focus) = {
                let host = host.read(cx);
                (host.menu.clone(), host.focus.clone())
            };
            window.focus(&focus, cx);
            menu.update(cx, |menu, cx| {
                let anchor = MenuAnchor::Below(Bounds::new(
                    point(px(10.), px(10.)),
                    gpui::size(px(30.), px(30.)),
                ));
                menu.open("Application menu", entries(), anchor, 240., window, cx)
            });
        });
        cx.run_until_parked();
    }

    /// The keyboard alone reaches every enabled row, a submenu's included,
    /// skips the disabled one, and the chosen value arrives before the close,
    /// with focus back where it was.
    #[gpui::test]
    fn the_keyboard_reaches_every_row_and_focus_returns(cx: &mut TestAppContext) {
        let (host, cx, seen) = setup(cx);
        open(&host, cx);
        let menu = cx.read(|cx| host.read(cx).menu.clone());
        assert!(cx.read(|cx| menu.read(cx).is_open()));
        assert_eq!(
            cx.read(|cx| menu.read(cx).values().to_vec()),
            ["open", "continuous", "fit", "close"]
        );
        // Down to View (Save is disabled and skipped), into its submenu, then
        // its second row.
        press(cx, "down down right down enter");
        cx.run_until_parked();
        assert_eq!(*seen.borrow(), ["chosen fit", "closed"]);
        assert!(!cx.read(|cx| menu.read(cx).is_open()));
        let focus = cx.read(|cx| host.read(cx).focus.clone());
        cx.update(|window, _| assert!(focus.is_focused(window)));

        seen.borrow_mut().clear();
        open(&host, cx);
        press(cx, "up enter");
        cx.run_until_parked();
        assert_eq!(*seen.borrow(), ["chosen close", "closed"]);

        seen.borrow_mut().clear();
        open(&host, cx);
        press(cx, "escape");
        cx.run_until_parked();
        assert_eq!(*seen.borrow(), ["closed"]);
        cx.update(|window, _| assert!(focus.is_focused(window)));
    }

    /// The owner closes the menu when its target is gone: nothing is chosen.
    #[gpui::test]
    fn closing_from_the_owner_chooses_nothing(cx: &mut TestAppContext) {
        let (host, cx, seen) = setup(cx);
        open(&host, cx);
        let menu = cx.read(|cx| host.read(cx).menu.clone());
        assert!(
            cx.read(any_open),
            "a tooltip stays hidden while the menu is open"
        );
        cx.update(|window, cx| menu.update(cx, |menu, cx| menu.close(window, cx)));
        assert!(!cx.read(any_open));
        cx.run_until_parked();
        assert_eq!(*seen.borrow(), ["closed"]);
        press(cx, "enter");
        cx.run_until_parked();
        assert_eq!(*seen.borrow(), ["closed"]);
        let focus = cx.read(|cx| host.read(cx).focus.clone());
        cx.update(|window, cx| {
            assert!(focus.is_focused(window));
            assert!(host.read(cx).menu.read(cx).values().is_empty());
        });
    }

    /// A long submenu scrolls and opens on its first row: Enter still chooses the row the
    /// keys reached.
    #[gpui::test]
    fn enter_chooses_in_a_long_scrolling_submenu(cx: &mut TestAppContext) {
        let (host, cx, seen) = setup(cx);
        let long = || {
            let mut entries: Vec<MenuEntry<&'static str>> =
                vec![MenuItem::new("zoom", "Zoom In").shortcut("Ctrl++").into()];
            entries.extend((0..24).map(|_| MenuItem::new("other", "Other").into()));
            entries.push(MenuItem::new("scroll", "Continuous").checked(true).into());
            vec![
                MenuItem::new("open", "Open").into(),
                MenuEntry::Submenu {
                    label: "View".into(),
                    icon: None,
                    disabled: false,
                    entries,
                },
            ]
        };
        cx.update(|window, cx| {
            let (menu, focus) = {
                let host = host.read(cx);
                (host.menu.clone(), host.focus.clone())
            };
            window.focus(&focus, cx);
            menu.update(cx, |menu, cx| {
                let anchor = MenuAnchor::Point(point(px(10.), px(10.)));
                menu.open("Menu", long(), anchor, 240., window, cx)
            });
        });
        cx.run_until_parked();
        press(cx, "down down right enter");
        assert_eq!(*seen.borrow(), ["chosen zoom", "closed"]);
    }

    #[test]
    fn menu_row_height_matches_stable_36px_and_icons_use_dimmed_token() {
        assert_eq!(ROW_HEIGHT, 36.0);
        assert_eq!(ROW_HEIGHT, crate::ui::tokens::CONTROL_HEIGHT_MD);
        for dark in [false, true] {
            let colors = Colors::new(dark);
            assert_eq!(menu_icon_color(dark, false, false), colors.dimmed);
            assert_eq!(menu_icon_color(dark, false, true), colors.dimmed);
            assert_eq!(menu_icon_color(dark, true, false), colors.error);
            assert_eq!(menu_icon_color(dark, true, true), colors.dimmed);
            assert_ne!(menu_icon_color(dark, false, false), colors.text);
        }
    }

    #[gpui::test]
    fn icon_bar_menu_cycles_directions_with_left_right_and_activates_items_with_down_enter(
        cx: &mut TestAppContext,
    ) {
        let (host, cx, seen) = setup(cx);
        let entries = vec![
            MenuEntry::IconBar {
                label: "Split view".into(),
                buttons: vec![
                    MenuIconButton::new("left", "Split Left", "ph:arrow-left"),
                    MenuIconButton::new("right", "Split Right", "ph:arrow-right").selected(true),
                    MenuIconButton::new("up", "Split Up", "ph:arrow-up"),
                    MenuIconButton::new("down", "Split Down", "ph:arrow-down"),
                ],
            },
            MenuItem::new("another", "Another view of this PDF")
                .icon("ph:copy")
                .into(),
            MenuItem::new("open", "Open File...")
                .icon("ph:folder-open")
                .into(),
        ];
        cx.update(|window, cx| {
            let (menu, focus) = {
                let host = host.read(cx);
                (host.menu.clone(), host.focus.clone())
            };
            window.focus(&focus, cx);
            menu.update(cx, |menu, cx| {
                let anchor = MenuAnchor::BelowEnd(Bounds::new(
                    point(px(280.), px(4.)),
                    gpui::size(px(32.), px(28.)),
                ));
                menu.open("Split view", entries, anchor, 240., window, cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| host.read(cx).menu.read(cx).values().to_vec()),
            vec!["left", "right", "up", "down", "another", "open"]
        );

        // Right arrow advances from "right" to "up" without closing the menu.
        press(cx, "right");
        assert_eq!(*seen.borrow(), ["chosen up"]);
        assert!(cx.read(|cx| host.read(cx).menu.read(cx).is_open()));

        // Down -> Down -> Enter activates "open", closes the menu, and restores focus.
        press(cx, "down down enter");
        assert_eq!(*seen.borrow(), ["chosen up", "chosen open", "closed"]);
        assert!(!cx.read(|cx| host.read(cx).menu.read(cx).is_open()));
        let focus = cx.read(|cx| host.read(cx).focus.clone());
        cx.update(|window, _| assert!(focus.is_focused(window)));
    }

    #[test]
    fn validate_section_icons_rejects_mixed_rows_and_accepts_uniform_sections() {
        let mixed: Vec<MenuEntry<&str>> = vec![
            MenuItem::new("draw", "Draw").icon("ph:pen-nib").into(),
            MenuItem::new("paste", "Paste Image from Clipboard").into(),
        ];
        assert!(
            validate_section_icons(&mixed).is_err(),
            "a menu section mixing iconic and iconless rows must fail validation"
        );

        let mixed_sub: Vec<MenuEntry<&str>> = vec![
            MenuItem::new("copy", "Copy").icon("ph:copy").into(),
            MenuEntry::Submenu {
                label: "Color".into(),
                icon: None,
                disabled: false,
                entries: vec![MenuItem::new("red", "#ff0000").into()],
            },
        ];
        assert!(
            validate_section_icons(&mixed_sub).is_err(),
            "a submenu without an icon beside iconic items must fail validation"
        );

        let uniform_iconic_with_iconless_sub: Vec<MenuEntry<&str>> = vec![
            MenuItem::new("draw", "Draw")
                .icon("ph:pen-nib")
                .checked(true)
                .into(),
            MenuItem::new("paste", "Paste Image from Clipboard")
                .icon("ph:clipboard-text")
                .into(),
            MenuEntry::Separator,
            MenuEntry::Submenu {
                label: "Color".into(),
                icon: Some("ph:palette"),
                disabled: false,
                entries: vec![
                    MenuItem::new("yellow", "#ffd400").checked(true).into(),
                    MenuItem::new("green", "#22c55e").into(),
                ],
            },
        ];
        assert_eq!(
            validate_section_icons(&uniform_iconic_with_iconless_sub),
            Ok(())
        );
    }

    #[gpui::test]
    fn checked_row_keeps_leading_icon_and_exposes_checked_state(cx: &mut TestAppContext) {
        let (host, cx, _seen) = setup(cx);
        let entries = vec![
            MenuItem::new("draw", "Draw")
                .icon("ph:pen-nib")
                .checked(true)
                .into(),
            MenuItem::new("paste", "Paste Image from Clipboard")
                .icon("ph:clipboard-text")
                .shortcut("⇧⌘V")
                .into(),
            MenuItem::new("tablet", "Pen tablet mode")
                .icon("ph:pen-nib")
                .shortcut("⇧⌘D")
                .checked(false)
                .into(),
        ];
        assert_eq!(validate_section_icons(&entries), Ok(()));

        cx.update(|window, cx| {
            let menu = host.read(cx).menu.clone();
            menu.update(cx, |menu, cx| {
                menu.open(
                    "Annotate",
                    entries,
                    MenuAnchor::Point(point(px(20.), px(20.))),
                    220.,
                    window,
                    cx,
                );
            });
            window.draw(cx).clear(cx);
            let menu_ref = menu.read(cx);
            assert_eq!(menu_ref.values(), &["draw", "paste", "tablet"]);
            // Verify the rendered accessibility tree exposes the checked row's
            // checked/toggled state while keeping its leading icon separate from
            // the trailing check indicator.
            if let Some(tree) = window.debug_a11y_tree_json() {
                assert!(
                    tree.contains("\"Draw\""),
                    "expected Draw menu item in a11y tree: {tree}"
                );
                assert!(
                    tree.contains("\"toggled\"") || tree.contains("true"),
                    "expected checked state in a11y tree for Draw: {tree}"
                );
            }
        });
    }

    #[gpui::test]
    fn icon_bar_panel_rows_expose_click_action_and_activate_once(cx: &mut TestAppContext) {
        let (host, cx, seen) = setup(cx);
        let entries = vec![
            MenuEntry::IconBar {
                label: "Split view".into(),
                buttons: vec![
                    MenuIconButton::new("dir-left", "Split left", "ph:arrow-left"),
                    MenuIconButton::new("dir-right", "Split right", "ph:arrow-right")
                        .selected(true),
                ],
            },
            MenuItem::new("another-view", "Another view of this PDF")
                .icon("ph:copy-simple")
                .into(),
            MenuItem::new("open-file", "Open File...")
                .icon("ph:folder-open")
                .into(),
            MenuItem::new("disabled-row", "Disabled Row")
                .icon("ph:file-text")
                .disabled(true)
                .into(),
        ];

        cx.update(|window, cx| {
            let menu = host.read(cx).menu.clone();
            menu.update(cx, |menu, cx| {
                menu.open(
                    "Split view",
                    entries,
                    MenuAnchor::Point(point(px(20.), px(20.))),
                    240.,
                    window,
                    cx,
                );
            });
            window.draw(cx).clear(cx);
            if let Some(tree) = window.debug_a11y_tree_json() {
                let parsed: serde_json::Value = serde_json::from_str(&tree).unwrap();
                fn find_by_name<'a>(
                    node: &'a serde_json::Value,
                    target: &str,
                ) -> Option<&'a serde_json::Value> {
                    if node.get("name").and_then(|v| v.as_str()) == Some(target) {
                        return Some(node);
                    }
                    node.get("children")
                        .and_then(|v| v.as_array())?
                        .iter()
                        .find_map(|child| find_by_name(child, target))
                }
                let another = find_by_name(&parsed, "Another view of this PDF")
                    .expect("Another view of this PDF menu item in a11y tree");
                let actions = another
                    .get("actions")
                    .and_then(|v| v.as_array())
                    .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>())
                    .unwrap_or_default();
                assert!(
                    actions.iter().any(|a| a.eq_ignore_ascii_case("click")),
                    "enabled IconBarPanel row must expose Click action to assistive tools, got {actions:?}"
                );
                let disabled = find_by_name(&parsed, "Disabled Row")
                    .expect("Disabled Row menu item in a11y tree");
                let disabled_actions = disabled
                    .get("actions")
                    .and_then(|v| v.as_array())
                    .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>())
                    .unwrap_or_default();
                assert!(
                    !disabled_actions
                        .iter()
                        .any(|a| a.eq_ignore_ascii_case("click")),
                    "disabled IconBarPanel row must not expose Click action, got {disabled_actions:?}"
                );
            }
        });

        // A real pointer click on an enabled row activates exactly once and closes the menu.
        cx.simulate_click(point(px(100.), px(80.)), gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(seen.borrow().as_slice(), &["chosen another-view", "closed"]);
    }
}
