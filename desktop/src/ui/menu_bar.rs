//! In-window application menu bar for Windows and Linux (C4, W31, W32).
//!
//! Mounted inside Track F's `chrome::menu_bar_slot` on drawn title rows (never
//! on macOS, and never when `systemTitleBar` is enabled). Reads directly from
//! `cx.get_menus()` so every capability, locale and Recents update stays in
//! lockstep with `shell::menus::build`, renders dropdowns through
//! `gpui_component::menu::PopupMenu`, and supports mouse, hover-switch, `F10`,
//! bare `Alt` tap, arrow navigation, and `Escape` focus restoration.
//!
//! All top-level menus sit inline in the title row when the window is at least
//! `960 px` wide and the caller has room for them there. Otherwise (narrow
//! windows or split panes) the bar collapses into a single compact menu button
//! (`34 px`) whose dropdown holds every top-level menu as a submenu so tabs and
//! the title-row drag area stay clear.
use super::chrome;
use crate::shell::{settings::Settings, theme::Theme};
use gpui::{
    Anchor, App, Context, DismissEvent, Entity, FocusHandle, Focusable, Font, FontWeight, Global,
    InteractiveElement, IntoElement, MouseButton, OwnedMenu, OwnedMenuItem, ParentElement, Pixels,
    Render, Role, StatefulInteractiveElement, Styled, Subscription, TextRun, WeakEntity, Window,
    WindowId, anchored, deferred, div, prelude::FluentBuilder, px, svg,
};
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use std::collections::HashMap;

const BAR_CONTEXT: &str = "AppMenuBar";
const COMPACT_THRESHOLD: f32 = 960.;
const COMPACT_WIDTH: f32 = 34.;
const ITEM_FONT_SIZE: f32 = 12.;
const ITEM_HEIGHT: f32 = 24.;
const ITEM_PADDING_X: f32 = 6.;
const ITEM_GAP: f32 = 1.;
const BAR_PADDING_X: f32 = 2.;
const POPUP_MARGIN: f32 = 8.;
const POPUP_CHROME_Y: f32 = 4.;
const MIN_POPUP_HEIGHT: f32 = 96.;

/// Maximum height of a top-level menu dropdown so it stays strictly below the
/// title row and inside the visible window (including Linux CSD shadow insets)
/// without triggering `anchored`'s upward snap over its own trigger label.
fn dropdown_max_height(window: &Window) -> Pixels {
    let paddings = gpui_component::window_paddings(window);
    let inset = window.client_inset().unwrap_or(px(0.));
    let top = paddings.top.max(inset);
    let bottom = paddings.bottom.max(inset);
    (window.viewport_size().height - top - bottom - px(chrome::ROW + POPUP_MARGIN + POPUP_CHROME_Y))
        .max(px(MIN_POPUP_HEIGHT))
}

#[derive(Default)]
struct MenuBarRegistry {
    bars: HashMap<WindowId, WeakEntity<InWindowMenuBar>>,
}

impl Global for MenuBarRegistry {}

impl MenuBarRegistry {
    fn get_bar(&self, id: WindowId) -> Option<Entity<InWindowMenuBar>> {
        self.bars.get(&id).and_then(WeakEntity::upgrade)
    }

    fn register(&mut self, id: WindowId, bar: &Entity<InWindowMenuBar>) {
        self.bars.retain(|_, weak| weak.upgrade().is_some());
        self.bars.insert(id, bar.downgrade());
    }
}

/// Installs keyboard activation (`F10`, bare `Alt` tap synthesized by GPUI on
/// unmodified release, and `Left`/`Right` top-level menu cycling) for
/// Windows/Linux in-window menu bars.
pub fn install(cx: &mut App) {
    if !cx.has_global::<MenuBarRegistry>() {
        cx.set_global(MenuBarRegistry::default());
    }
    cx.intercept_keystrokes(|event, window, cx| {
        let window_id = window.window_handle().window_id();
        let Some(bar) = cx
            .try_global::<MenuBarRegistry>()
            .and_then(|reg| reg.get_bar(window_id))
        else {
            return;
        };
        let stroke = &event.keystroke;
        let m = stroke.modifiers;
        let plain = !m.control && !m.platform && !m.alt && !m.shift && !m.function;
        if plain && (stroke.key == "f10" || stroke.key == "alt") {
            cx.stop_propagation();
            bar.update(cx, |bar, cx| bar.toggle_keyboard(window, cx));
            return;
        }
        // When an inline top-level menu popup is focused (not compact mode and
        // not a nested submenu), Left and Right cycle across top-level menus.
        if plain && (stroke.key == "left" || stroke.key == "right") {
            let can_cycle = {
                let state = bar.read(cx);
                !state.compact && state.top_level_popup_focused(window, cx)
            };
            if can_cycle {
                cx.stop_propagation();
                let forward = stroke.key == "right";
                bar.update(cx, |bar, cx| bar.step_menu(forward, window, cx));
            }
        }
    })
    .detach();
}

/// Refreshes every mounted in-window menu bar after `cx.set_menus(...)`.
pub fn sync(cx: &mut App) {
    if !cx.has_global::<MenuBarRegistry>() {
        return;
    }
    let bars: Vec<Entity<InWindowMenuBar>> = {
        let reg = cx.global_mut::<MenuBarRegistry>();
        reg.bars.retain(|_, weak| weak.upgrade().is_some());
        reg.bars.values().filter_map(WeakEntity::upgrade).collect()
    };
    for bar in bars {
        bar.update(cx, |bar, cx| bar.on_menus_changed(cx));
    }
}

/// Returns the Windows/Linux in-window menu bar slot for `chrome::menu_bar_slot`.
/// Always `None` on macOS (native menu bar) and when `Frame::System` is chosen.
pub fn slot(
    theme: Theme,
    room: Pixels,
    window: &mut Window,
    cx: &mut App,
) -> Option<chrome::MenuBarSlot> {
    if cfg!(target_os = "macos") || chrome::Frame::chosen(cx) == chrome::Frame::System {
        return None;
    }
    slot_for_window(theme, room, window, cx)
}

fn is_compact(viewport_width: Pixels) -> bool {
    f32::from(viewport_width) < COMPACT_THRESHOLD
}

fn slot_for_window(
    theme: Theme,
    room: Pixels,
    window: &mut Window,
    cx: &mut App,
) -> Option<chrome::MenuBarSlot> {
    let menus = cx.get_menus().unwrap_or_default();
    if menus.is_empty() {
        return None;
    }
    let full = measure_bar_width(&menus, theme, window);
    let compact = is_compact(window.viewport_size().width) || full > room;
    let bar = window.use_keyed_state("in-window-menu-bar", cx, |_, cx| {
        InWindowMenuBar::new(theme, compact, cx)
    });
    bar.update(cx, |bar, _| {
        bar.theme = theme;
        if bar.compact != compact {
            bar.compact = compact;
            bar.selected = None;
            bar.popup = None;
        }
    });
    if !cx.has_global::<MenuBarRegistry>() {
        cx.set_global(MenuBarRegistry::default());
    }
    let window_id = window.window_handle().window_id();
    cx.global_mut::<MenuBarRegistry>().register(window_id, &bar);
    let width = if compact { px(COMPACT_WIDTH) } else { full };
    Some(chrome::MenuBarSlot::new(width, bar))
}

fn measure_bar_width(menus: &[OwnedMenu], theme: Theme, window: &Window) -> Pixels {
    let font = Font {
        weight: FontWeight::MEDIUM,
        ..gpui::font(crate::ui::FONT)
    };
    let font_size = px(ITEM_FONT_SIZE);
    let text_system = window.text_system();
    let mut total = BAR_PADDING_X * 2.;
    for (ix, menu) in menus.iter().enumerate() {
        if ix > 0 {
            total += ITEM_GAP;
        }
        let run = TextRun {
            len: menu.name.len(),
            font: font.clone(),
            color: theme.text,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let text_width = if menu.name.is_empty() {
            0.
        } else {
            f32::from(
                text_system
                    .shape_line(menu.name.clone(), font_size, &[run], None)
                    .width,
            )
        };
        // Round up each button's advance + horizontal padding so the slot
        // never crowds the caption buttons or the free drag space.
        total += text_width.ceil() + ITEM_PADDING_X * 2. + 2.;
    }
    px(total.ceil())
}

fn populate_popup(
    mut menu: PopupMenu,
    items: &[OwnedMenuItem],
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    for item in items {
        match item {
            OwnedMenuItem::Action {
                name,
                action,
                checked,
                disabled,
                ..
            } => {
                menu = menu.item(
                    PopupMenuItem::new(name.clone())
                        .action(action.boxed_clone())
                        .disabled(*disabled)
                        .checked(*checked),
                );
            }
            OwnedMenuItem::Separator => {
                menu = menu.separator();
            }
            OwnedMenuItem::Submenu(sub) => {
                let items = sub.items.clone();
                menu = menu.submenu(sub.name.clone(), window, cx, move |sub_menu, window, cx| {
                    populate_popup(sub_menu, &items, window, cx)
                });
            }
            OwnedMenuItem::SystemMenu(_) => {}
        }
    }
    menu
}

fn populate_compact_popup(
    mut menu: PopupMenu,
    menus: &[OwnedMenu],
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    for owned in menus {
        let items = owned.items.clone();
        menu = menu.submenu(
            owned.name.clone(),
            window,
            cx,
            move |sub_menu, window, cx| populate_popup(sub_menu, &items, window, cx),
        );
    }
    menu
}

struct InWindowMenuBar {
    theme: Theme,
    compact: bool,
    selected: Option<usize>,
    action_context: Option<FocusHandle>,
    popup: Option<(usize, Entity<PopupMenu>, Subscription)>,
    #[cfg(test)]
    popup_bounds: std::rc::Rc<std::cell::Cell<Option<gpui::Bounds<Pixels>>>>,
}

impl InWindowMenuBar {
    fn new(theme: Theme, compact: bool, _cx: &mut Context<Self>) -> Self {
        Self {
            theme,
            compact,
            selected: None,
            action_context: None,
            popup: None,
            #[cfg(test)]
            popup_bounds: std::rc::Rc::new(std::cell::Cell::new(None)),
        }
    }

    fn top_level_popup_focused(&self, window: &Window, cx: &App) -> bool {
        self.selected.is_some()
            && self
                .popup
                .as_ref()
                .is_some_and(|(_, popup, _)| popup.read(cx).focus_handle(cx).is_focused(window))
    }

    fn on_menus_changed(&mut self, cx: &mut Context<Self>) {
        let count = cx.get_menus().map_or(0, |m| m.len());
        if self.selected.is_some_and(|ix| ix >= count) {
            self.selected = None;
            self.popup = None;
            self.action_context = None;
        }
        cx.notify();
    }

    fn toggle_keyboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected.is_some() {
            self.set_selected(None, window, cx);
        } else if cx.get_menus().is_some_and(|m| !m.is_empty()) {
            self.set_selected(Some(0), window, cx);
        }
    }

    fn toggle_index(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let next = if self.selected == Some(ix) {
            None
        } else {
            Some(ix)
        };
        self.set_selected(next, window, cx);
    }

    fn step_menu(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(selected) = self.selected else {
            return;
        };
        let len = cx.get_menus().map_or(0, |m| m.len());
        if len == 0 {
            return;
        }
        let next = if forward {
            if selected + 1 >= len { 0 } else { selected + 1 }
        } else if selected == 0 {
            len - 1
        } else {
            selected - 1
        };
        self.set_selected(Some(next), window, cx);
    }

    fn set_selected(&mut self, ix: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let menus = cx.get_menus().unwrap_or_default();
        let ix = ix.filter(|&i| {
            if self.compact {
                i == 0 && !menus.is_empty()
            } else {
                i < menus.len()
            }
        });
        if self.selected.is_none() && ix.is_some() {
            self.action_context = window.focused(cx);
        }
        // Drop any previous popup and its dismiss subscription first so
        // switching menus does not bounce back into `handle_popup_dismiss`.
        self.popup = None;
        if let Some(ix) = ix {
            let action_context = self.action_context.clone();
            let max_h = dropdown_max_height(window);
            let popup = if self.compact {
                let all = menus.clone();
                let label = cx
                    .global::<Settings>()
                    .active
                    .strings
                    .text("toolbar.appMenu")
                    .to_owned();
                PopupMenu::build(window, cx, move |menu, window, cx| {
                    let menu = menu
                        .accessibility_label(label)
                        .scrollable(true)
                        .max_h(max_h);
                    let menu = match action_context {
                        Some(context) => menu.action_context(context),
                        None => menu,
                    };
                    populate_compact_popup(menu, &all, window, cx)
                })
            } else {
                let owned = &menus[ix];
                let items = owned.items.clone();
                let name = owned.name.clone();
                PopupMenu::build(window, cx, move |menu, window, cx| {
                    let menu = menu.accessibility_label(name).scrollable(true).max_h(max_h);
                    let menu = match action_context {
                        Some(context) => menu.action_context(context),
                        None => menu,
                    };
                    populate_popup(menu, &items, window, cx)
                })
            };
            let sub = cx.subscribe_in(&popup, window, Self::handle_popup_dismiss);
            let focus_handle = popup.read(cx).focus_handle(cx);
            focus_handle.focus(window, cx);
            self.popup = Some((ix, popup, sub));
            self.selected = Some(ix);
        } else {
            self.selected = None;
            if let Some(previous) = self.action_context.take() {
                previous.focus(window, cx);
            }
        }
        cx.notify();
    }

    fn handle_popup_dismiss(
        &mut self,
        _: &Entity<PopupMenu>,
        _: &DismissEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.popup = None;
        self.selected = None;
        if let Some(previous) = self.action_context.take() {
            previous.focus(window, cx);
        }
        cx.notify();
    }
}

impl Render for InWindowMenuBar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let menus = cx.get_menus().unwrap_or_default();
        let theme = self.theme;
        let active_ix = self.selected;
        let active_popup = self
            .popup
            .as_ref()
            .map(|(ix, popup, _)| (*ix, popup.clone()));

        if self.compact {
            let open = active_ix == Some(0);
            let popup = active_popup.map(|(_, popup)| popup);
            let label = cx
                .global::<Settings>()
                .active
                .strings
                .text("toolbar.appMenu")
                .to_owned();
            return div()
                .id("in-window-menu-bar")
                .role(Role::MenuBar)
                .key_context(BAR_CONTEXT)
                .relative()
                .flex()
                .items_center()
                .justify_center()
                .w(px(COMPACT_WIDTH))
                .h(px(chrome::ROW))
                .child(
                    div()
                        .id("menu-bar-compact")
                        .role(Role::MenuItem)
                        .aria_label(label)
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(ITEM_HEIGHT))
                        .rounded(px(4.))
                        .cursor_pointer()
                        .when(open, |d| d.bg(theme.selected))
                        .hover(move |s| s.bg(theme.hover))
                        .child(svg().path("ph:list").size(px(14.)).text_color(theme.text))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                                this.toggle_index(0, window, cx);
                            }),
                        ),
                )
                .when_some(popup, |d, popup| {
                    d.child(
                        div()
                            .absolute()
                            .top(px(chrome::ROW))
                            .left_0()
                            .child(deferred(
                                anchored()
                                    .anchor(Anchor::TopLeft)
                                    .snap_to_window_with_margin(px(POPUP_MARGIN))
                                    .child(div().occlude().child(popup)),
                            )),
                    )
                });
        }

        div()
            .id("in-window-menu-bar")
            .role(Role::MenuBar)
            .key_context(BAR_CONTEXT)
            .flex()
            .items_center()
            .h(px(chrome::ROW))
            .px(px(BAR_PADDING_X))
            .gap(px(ITEM_GAP))
            .children(menus.into_iter().enumerate().map(|(ix, menu)| {
                let open = active_ix == Some(ix);
                let popup = active_popup
                    .as_ref()
                    .filter(|(p_ix, _)| *p_ix == ix)
                    .map(|(_, popup)| popup.clone());
                div()
                    .id(("menu-bar-item", ix))
                    .relative()
                    .flex()
                    .items_center()
                    .h(px(chrome::ROW))
                    .child(
                        div()
                            .id(("menu-bar-trigger", ix))
                            .role(Role::MenuItem)
                            .aria_label(menu.name.clone())
                            .flex()
                            .items_center()
                            .h(px(ITEM_HEIGHT))
                            .px(px(ITEM_PADDING_X))
                            .rounded(px(4.))
                            .text_size(px(ITEM_FONT_SIZE))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .whitespace_nowrap()
                            .cursor_pointer()
                            .when(open, |d| d.bg(theme.selected))
                            .hover(move |s| s.bg(theme.hover))
                            .child(menu.name.clone())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    // Prevent title-row drag from claiming clicks on the bar.
                                    window.prevent_default();
                                    cx.stop_propagation();
                                    this.toggle_index(ix, window, cx);
                                }),
                            ),
                    )
                    .on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                        if *hovered && this.selected.is_some() && this.selected != Some(ix) {
                            this.set_selected(Some(ix), window, cx);
                        }
                    }))
                    .when_some(popup, |d, popup| {
                        // Position the dropdown directly below the title row so
                        // top-level menu labels remain visible while browsing.
                        #[cfg(test)]
                        let probe = self.popup_bounds.clone();
                        let container = div().relative().occlude().child(popup);
                        #[cfg(test)]
                        let container = container.child(
                            gpui::canvas(
                                move |bounds, _, _| probe.set(Some(bounds)),
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .inset_0(),
                        );
                        d.child(
                            div()
                                .absolute()
                                .top(px(chrome::ROW))
                                .left_0()
                                .child(deferred(
                                    anchored()
                                        .anchor(Anchor::TopLeft)
                                        .snap_to_window_with_margin(px(POPUP_MARGIN))
                                        .child(container),
                                )),
                        )
                    })
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::settings::Settings;
    use gpui::{
        Menu, MenuItem, Modifiers, ModifiersChangedEvent, TestAppContext, VisualTestContext, size,
    };

    gpui::actions!(menu_bar_test, [TestPing]);

    struct Harness {
        focus: FocusHandle,
        pings: usize,
        last_width: Pixels,
        room: Pixels,
    }

    impl Render for Harness {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let theme = Theme::new(false);
            let slot = slot_for_window(theme, self.room, window, cx);
            self.last_width = slot.as_ref().map_or(px(0.), |s| s.width);
            div()
                .id("harness")
                .track_focus(&self.focus)
                .on_action(cx.listener(|this, _: &TestPing, _, _| {
                    this.pings += 1;
                }))
                .size_full()
                .children(slot.map(|s| s.element))
        }
    }

    fn setup(cx: &mut TestAppContext, width: f32) -> (Entity<Harness>, VisualTestContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            cx.set_menus(vec![
                Menu::new("File").items([MenuItem::action("Ping", TestPing)]),
                Menu::new("Edit").items([MenuItem::separator()]),
                Menu::new("View").items([]),
            ]);
        });
        let handle = cx.open_window(size(px(width), px(720.)), |window, cx| {
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            Harness {
                focus,
                pings: 0,
                last_width: px(0.),
                room: px(10_000.),
            }
        });
        let view = handle.entity(cx).unwrap();
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.refresh().unwrap();
        cx.run_until_parked();
        (view, cx)
    }

    /// A wide window whose title row has no room for every menu (a split pane).
    #[gpui::test]
    fn the_bar_is_compact_when_it_does_not_fit(cx: &mut TestAppContext) {
        let (harness, mut cx) = setup(cx, 1400.);
        let width = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.read(|cx| harness.read(cx).last_width)
        };
        let full = width(&mut cx);
        assert!(full > px(COMPACT_WIDTH));
        for (room, shown) in [(full - px(1.), px(COMPACT_WIDTH)), (full, full)] {
            harness.update(&mut cx, |harness, cx| {
                harness.room = room;
                cx.notify();
            });
            assert_eq!(width(&mut cx), shown);
        }
    }

    #[gpui::test]
    fn f10_and_bare_alt_toggle_menu_bar_and_arrows_cycle_menus(cx: &mut TestAppContext) {
        let (view, mut cx) = setup(cx, 1280.);
        let window_id = cx.update(|window, _| window.window_handle().window_id());
        let width = view.read_with(&cx, |h, _| h.last_width);
        assert!(
            width > px(80.),
            "inline bar reserves positive width for File/Edit/View at 1280px, got {width:?}"
        );

        let bar = cx
            .update(|_, cx| cx.global::<MenuBarRegistry>().get_bar(window_id))
            .expect("menu bar registered for window");
        assert_eq!(bar.read_with(&cx, |b, _| b.selected), None);

        // F10 opens the first menu (File).
        cx.simulate_keystrokes("f10");
        cx.run_until_parked();
        assert_eq!(bar.read_with(&cx, |b, _| b.selected), Some(0));

        // Right arrow cycles to Edit, then View, then Left returns to Edit.
        cx.simulate_keystrokes("right");
        cx.run_until_parked();
        assert_eq!(bar.read_with(&cx, |b, _| b.selected), Some(1));

        cx.simulate_keystrokes("right");
        cx.run_until_parked();
        assert_eq!(bar.read_with(&cx, |b, _| b.selected), Some(2));

        cx.simulate_keystrokes("left");
        cx.run_until_parked();
        assert_eq!(bar.read_with(&cx, |b, _| b.selected), Some(1));

        // Escape dismisses and restores focus to the harness.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(bar.read_with(&cx, |b, _| b.selected), None);
        let focused = cx.update(|window, cx| view.read(cx).focus.is_focused(window));
        assert!(focused, "Escape restores previous focus");

        // Bare Alt press + release opens menu 0 via GPUI's synthesized bare-modifier keystroke.
        cx.simulate_event(ModifiersChangedEvent {
            modifiers: Modifiers {
                alt: true,
                ..Default::default()
            },
            capslock: Default::default(),
        });
        cx.simulate_event(ModifiersChangedEvent {
            modifiers: Modifiers::default(),
            capslock: Default::default(),
        });
        cx.run_until_parked();
        assert_eq!(bar.read_with(&cx, |b, _| b.selected), Some(0));

        // Bare Alt tap again closes it.
        cx.simulate_event(ModifiersChangedEvent {
            modifiers: Modifiers {
                alt: true,
                ..Default::default()
            },
            capslock: Default::default(),
        });
        cx.simulate_event(ModifiersChangedEvent {
            modifiers: Modifiers::default(),
            capslock: Default::default(),
        });
        cx.run_until_parked();
        assert_eq!(bar.read_with(&cx, |b, _| b.selected), None);

        // Alt + keystroke cancels the bare-Alt tap so Alt+Left never opens menus.
        cx.simulate_event(ModifiersChangedEvent {
            modifiers: Modifiers {
                alt: true,
                ..Default::default()
            },
            capslock: Default::default(),
        });
        cx.simulate_keystrokes("alt-left");
        cx.simulate_event(ModifiersChangedEvent {
            modifiers: Modifiers::default(),
            capslock: Default::default(),
        });
        cx.run_until_parked();
        assert_eq!(bar.read_with(&cx, |b, _| b.selected), None);
    }

    #[gpui::test]
    fn narrow_window_collapses_bar_to_compact_menu_preserving_tab_space(cx: &mut TestAppContext) {
        let (view, mut cx) = setup(cx, 900.);
        assert_eq!(view.read_with(&cx, |h, _| h.last_width), px(COMPACT_WIDTH));
        let window_id = cx.update(|window, _| window.window_handle().window_id());
        let bar = cx
            .update(|_, cx| cx.global::<MenuBarRegistry>().get_bar(window_id))
            .expect("menu bar registered for window");
        assert!(bar.read_with(&cx, |b, _| b.compact));
        cx.simulate_keystrokes("f10");
        cx.run_until_parked();
        assert_eq!(bar.read_with(&cx, |b, _| b.selected), Some(0));
    }

    #[gpui::test]
    fn choosing_a_menu_item_dispatches_into_the_saved_action_context(cx: &mut TestAppContext) {
        let (view, mut cx) = setup(cx, 1280.);
        cx.simulate_keystrokes("f10");
        cx.run_until_parked();
        // Down highlights the first item ("Ping"), Enter triggers TestPing.
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        assert_eq!(view.read_with(&cx, |h, _| h.pings), 1);
    }

    #[gpui::test]
    fn system_title_bar_and_macos_suppress_the_in_window_slot(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let mut settings = Settings::load(None);
            settings.active.system_title_bar = true;
            cx.set_global(settings);
            crate::ui::install(cx);
            cx.set_menus(vec![Menu::new("File").items([])]);
        });
        let (_, cx) = cx.add_window_view(|_, _| Empty);
        let has_slot =
            cx.update(|window, cx| slot(Theme::new(false), px(10_000.), window, cx).is_some());
        assert!(!has_slot, "system title bar must never mount in-window bar");
    }

    struct Empty;
    impl Render for Empty {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    struct FramedHarness {
        focus: FocusHandle,
        inset: Pixels,
        room: Pixels,
    }

    impl Render for FramedHarness {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            if self.inset > px(0.) {
                window.set_client_inset(self.inset);
            }
            let theme = Theme::new(false);
            let slot = slot_for_window(theme, self.room, window, cx);
            div()
                .id("framed-harness")
                .track_focus(&self.focus)
                .size_full()
                .p(self.inset)
                .child(
                    div()
                        .size_full()
                        .when(self.inset > px(0.), |d| d.border_1())
                        .children(slot.map(|s| s.element)),
                )
        }
    }

    fn assert_tall_view_menu_fits(cx: &mut TestAppContext, viewport_height: f32, inset: f32) {
        let inset = px(inset);
        let handle = cx.open_window(
            size(px(1280.) + inset * 2., px(viewport_height)),
            |window, cx| {
                let focus = cx.focus_handle();
                focus.focus(window, cx);
                FramedHarness {
                    focus,
                    inset,
                    room: px(10_000.),
                }
            },
        );
        let mut vcx = VisualTestContext::from_window(handle.into(), cx);
        vcx.refresh().unwrap();
        vcx.run_until_parked();

        // Open File (F10), then cycle to View (Right).
        vcx.simulate_keystrokes("f10 right");
        vcx.run_until_parked();
        vcx.refresh().unwrap();
        vcx.run_until_parked();

        let window_id = vcx.update(|window, _| window.window_handle().window_id());
        let bar = vcx
            .update(|_, cx| cx.global::<MenuBarRegistry>().get_bar(window_id))
            .expect("menu bar registered");
        let bounds = bar
            .read_with(&vcx, |b, _| b.popup_bounds.get())
            .expect("View popup bounds recorded");
        let border = if inset > px(0.) { px(1.) } else { px(0.) };
        let title_row_bottom = inset + border + px(chrome::ROW);
        let visible_bottom = px(viewport_height) - inset - border;
        assert!(
            bounds.top() >= title_row_bottom,
            "tall View menu must stay below the title row ({title_row_bottom:?}), got {bounds:?}"
        );
        assert!(
            bounds.bottom() <= visible_bottom,
            "tall View menu must stay inside the visible window ({visible_bottom:?}), got {bounds:?}"
        );
    }

    #[gpui::test]
    fn tall_view_menu_scrolls_below_title_row_in_840px_csd_window(cx: &mut TestAppContext) {
        let mut view_items = Vec::new();
        for ix in 0..28 {
            if ix > 0 && ix % 4 == 0 {
                view_items.push(MenuItem::separator());
            }
            view_items.push(MenuItem::action(format!("View Command {ix}"), TestPing));
        }
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            cx.set_menus(vec![
                Menu::new("File").items([MenuItem::action("Open", TestPing)]),
                Menu::new("View").items(view_items),
            ]);
        });
        // Mirror a 1280x840 visible Linux CSD window surrounded by gpui-component's
        // 20 px WindowBorder shadow on all four sides (1320x880 viewport).
        assert_tall_view_menu_fits(cx, 880., 20.);
        // Also verify a short 480 px window without client inset (Windows / SSD).
        assert_tall_view_menu_fits(cx, 480., 0.);
    }
}
