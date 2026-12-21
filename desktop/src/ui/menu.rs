//! Anchored menus: Stable's `AppDropdownMenu` and its context menus on the
//! library's popup menu.
//!
//! Feature code keeps an `Entity<Menu<T>>`, opens it with localized
//! [`MenuEntry`] rows at a [`MenuAnchor`], renders its layer with
//! [`menu_layer`] anywhere in the window, and subscribes to [`MenuChosen`]
//! for the row chosen and [`MenuClosed`] for every close. A row's value is
//! whatever it acts on, captured when the menu opened.

use crate::{
    shell::theme::Theme as Colors,
    ui::tokens::{CONTROL_HEIGHT_MD, OPACITY_DISABLED},
};
use gpui::{
    Anchor, AnyElement, App, AppContext as _, Bounds, Context, DismissEvent, Entity, EventEmitter,
    FocusHandle, Focusable as _, IntoElement, ParentElement as _, Pixels, Point, SharedString,
    Styled as _, Subscription, Window, anchored, deferred, div, point, prelude::FluentBuilder as _,
    px,
};
use gpui_component::{
    ActiveTheme as _, Icon, Sizable as _, Size,
    menu::{PopupMenu, PopupMenuItem},
};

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

/// One row of a menu.
pub enum MenuEntry<T> {
    Item(MenuItem<T>),
    Separator,
    /// A heading that cannot be chosen, such as the pages a page menu acts on.
    Label(SharedString),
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
}

/// A row was chosen. Emitted before [`MenuClosed`].
#[derive(Clone, Debug, PartialEq)]
pub struct MenuChosen<T>(pub T);

/// The menu closed: a row was chosen, Escape was pressed, the pointer went
/// down outside it, or its owner closed it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MenuClosed;

thread_local! {
    /// Menus open on this (the UI) thread: a tooltip does not show over one.
    static OPEN: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts one open menu while it lives.
struct Shown;

impl Shown {
    fn new() -> Self {
        OPEN.with(|open| open.set(open.get() + 1));
        Self
    }
}

impl Drop for Shown {
    fn drop(&mut self) {
        OPEN.with(|open| open.set(open.get().saturating_sub(1)));
    }
}

/// Whether a menu is open, so a tooltip stays hidden behind it (Stable hides it).
pub(super) fn any_open() -> bool {
    OPEN.with(|open| open.get() > 0)
}

struct Open {
    _shown: Shown,
    popup: Entity<PopupMenu>,
    anchor: MenuAnchor,
    previous: Option<FocusHandle>,
    _dismiss: Subscription,
}

pub struct Menu<T: 'static> {
    open: Option<Open>,
    /// What the open menu offers, in order with submenus flattened, for the diagnostic log.
    values: Vec<T>,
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
        entries: Vec<MenuEntry<T>>,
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
        let popup = PopupMenu::build(window, cx, |menu, window, cx| {
            let menu = menu
                .accessibility_label(label)
                .min_w(px(min_width))
                .when_some(previous.clone(), |menu, previous| {
                    menu.action_context(previous)
                });
            fill(menu, entries, &this, window, cx)
        });
        let dismiss = cx.subscribe_in(&popup, window, |menu, popup, _: &DismissEvent, _, cx| {
            if menu.open.as_ref().is_some_and(|open| open.popup == *popup) {
                menu.open = None;
                menu.values.clear();
                cx.emit(MenuClosed);
                cx.notify();
            }
        });
        popup.focus_handle(cx).focus(window, cx);
        self.open = Some(Open {
            _shown: Shown::new(),
            popup,
            anchor,
            previous,
            _dismiss: dismiss,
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
        if open.popup.focus_handle(cx).contains_focused(window, cx)
            && let Some(previous) = &open.previous
        {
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
            MenuEntry::Submenu {
                entries,
                disabled: false,
                ..
            } => collect(entries, values),
            _ => {}
        }
    }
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
        MenuEntry::Separator | MenuEntry::Label(_) => false,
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
            MenuEntry::Submenu {
                label,
                icon: name,
                disabled,
                entries,
            } => {
                let owner = owner.clone();
                let sub = PopupMenu::build(window, cx, move |sub, window, cx| {
                    fill(
                        sub.min_w(px(crate::ui::tokens::MENU_MIN_WIDTH)),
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
                // A checked row shows the check in its icon's place.
                let leading = icon(
                    if item.checked == Some(true) {
                        Some("ph:check")
                    } else {
                        item.icon
                    },
                    item.danger,
                    item.disabled,
                );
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
    };
    Some(
        deferred(
            anchored()
                .position(position)
                .anchor(corner)
                .snap_to_window_with_margin(px(8.))
                .child(open.popup.clone()),
        )
        .with_priority(MENU_PRIORITY)
        .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{InteractiveElement as _, Render, TestAppContext, VisualTestContext};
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
        assert!(any_open(), "a tooltip stays hidden while the menu is open");
        cx.update(|window, cx| menu.update(cx, |menu, cx| menu.close(window, cx)));
        assert!(!any_open());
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
}
