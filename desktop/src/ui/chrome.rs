//! Window chrome (C2, `electron/window/titleBar.ts`). A workspace window is
//! built with the system's title bar or with a drawn one, as the
//! `systemTitleBar` setting says when the window opens. A drawn title row is
//! the top panes' tab strips: this module reserves the system's controls at
//! its ends, draws the Windows and Linux caption buttons and the window menu
//! button, and makes the free strip space move the window. On Linux, the
//! outer `gpui_component::Root` already owns the client-decorated frame
//! (`window_border()`), its shadow inset and its resize hit zones.
use super::tokens;
use crate::shell::{settings::Settings, theme::Theme};
use gpui::{
    AnyElement, App, Decorations, Div, InteractiveElement, IntoElement, MouseButton, ParentElement,
    Pixels, Role, Stateful, StatefulInteractiveElement, Styled, TitlebarOptions, Window,
    WindowControlArea, WindowDecorations, WindowOptions, div, point, prelude::FluentBuilder, px,
    svg,
};
use std::{cell::Cell, rc::Rc};

/// Stable's `--app-tabbar-height`: the title row and every tab strip.
pub const ROW: f32 = tokens::TABBAR_HEIGHT;
/// The macOS traffic lights (`trafficLightPosition`) and the space kept for them.
const TRAFFIC_LIGHTS: (f32, f32) = (12., 11.);
const TRAFFIC_LIGHT_SPACE: f32 = 80.;
/// Stable keeps `--app-window-drag-space` (3rem) free at the row's end.
const DRAG_SPACE: f32 = 48.;
/// The Windows caption buttons are 46 px wide, as the overlay Electron draws.
const CAPTION_BUTTON: f32 = 46.;

/// How a window is built: the system's title bar, or the drawn title row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Frame {
    System,
    Drawn,
}

impl Frame {
    /// The `systemTitleBar` setting, read when a window opens.
    pub fn chosen(cx: &App) -> Self {
        if cx.global::<Settings>().active.system_title_bar {
            Self::System
        } else {
            Self::Drawn
        }
    }

    /// `options` for this frame, on every platform (`titleBarOptions`).
    pub fn window_options(
        self,
        title: gpui::SharedString,
        options: WindowOptions,
    ) -> WindowOptions {
        match self {
            Self::System => WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some(title),
                    ..Default::default()
                }),
                window_decorations: Some(WindowDecorations::Server),
                ..options
            },
            Self::Drawn => WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some(title),
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(TRAFFIC_LIGHTS.0), px(TRAFFIC_LIGHTS.1))),
                }),
                window_decorations: Some(WindowDecorations::Client),
                // The row moves the window itself, so a press on a tab stays a press.
                app_owns_titlebar_drag: true,
                ..options
            },
        }
    }

    /// Whether this window draws its title row now. A Linux window manager
    /// may keep its own decorations although the drawn row was asked for.
    pub fn drawn(self, window: &Window) -> bool {
        self == Self::Drawn
            && !window.is_fullscreen()
            && (!cfg!(target_os = "linux")
                || matches!(window.window_decorations(), Decorations::Client { .. }))
    }

    /// The space the title row keeps at its start and end for the system's
    /// controls, the window menu button, any Windows/Linux in-window menu bar
    /// (`menu_bar_width`), and the free drag space.
    pub fn reserve(self, window: &Window, menu_bar_width: Pixels) -> (Pixels, Pixels) {
        if !self.drawn(window) {
            return (px(0.), px(0.));
        }
        reserve_for_platform(
            cfg!(target_os = "macos"),
            caption_buttons(window),
            menu_bar_width,
        )
    }
}

fn reserve_for_platform(macos: bool, buttons: usize, menu_bar_width: Pixels) -> (Pixels, Pixels) {
    if macos {
        (px(TRAFFIC_LIGHT_SPACE), px(DRAG_SPACE))
    } else {
        (
            px(ROW),
            px(buttons as f32 * CAPTION_BUTTON + DRAG_SPACE) + menu_bar_width.max(px(0.)),
        )
    }
}

/// An in-window menu bar (C4, Track E) mounted in the drawn title row on
/// Windows and Linux immediately before the caption buttons. Its `width` is
/// added to `Frame::reserve`'s end space so top-pane tabs and the free drag
/// handle stop before the bar.
pub struct MenuBarSlot {
    pub element: AnyElement,
    pub width: Pixels,
}

impl MenuBarSlot {
    /// Constructs a slot entry for Track E's C4 Windows/Linux menu bar.
    #[allow(dead_code)]
    pub fn new(width: Pixels, element: impl IntoElement) -> Self {
        Self {
            element: element.into_any_element(),
            width: width.max(px(0.)),
        }
    }
}

/// Builds the Windows/Linux in-window menu bar for the drawn title row.
/// Returns `None` until Track E wires the C4 menu bar here, and always `None`
/// on macOS (which uses the system menu bar).
pub fn menu_bar_slot(_theme: Theme, _window: &mut Window, _cx: &mut App) -> Option<MenuBarSlot> {
    if cfg!(target_os = "macos") {
        return None;
    }
    None
}

/// The caption buttons a drawn Windows or Linux row shows.
fn caption_buttons(window: &Window) -> usize {
    if cfg!(target_os = "macos") {
        return 0;
    }
    let controls = window.window_controls();
    1 + usize::from(!cfg!(target_os = "linux") || controls.minimize)
        + usize::from(!cfg!(target_os = "linux") || controls.maximize)
}

/// Localized names for the caption buttons.
pub struct Labels {
    pub minimize: String,
    pub maximize: String,
    pub restore: String,
    pub close: String,
    pub menu: String,
}

/// State for a press on the drawn title row's free space, owned by the
/// workspace window so a re-render between mouse-down and motion (or between
/// double-click presses) preserves the gesture.
#[derive(Default)]
pub struct DragState {
    free: Cell<bool>,
    moving: Cell<bool>,
}

impl DragState {
    fn press(&self, default_prevented: bool) {
        let free = !default_prevented;
        self.free.set(free);
        self.moving.set(free);
    }

    fn release(&self) {
        self.moving.set(false);
    }

    fn take_move(&self, pressed_button: Option<MouseButton>) -> bool {
        if pressed_button != Some(MouseButton::Left) {
            self.moving.set(false);
            false
        } else {
            self.moving.replace(false)
        }
    }

    fn take_double_click(&self, click_count: usize, standard_click: bool) -> bool {
        self.free.replace(false) && click_count == 2 && standard_click
    }
}

/// Makes `row` the window's move handle: a press on its free space moves the
/// window, a double click maximizes it as the system does, and on Linux a
/// right click opens the window menu. Controls on the row keep their presses
/// (they prevent the default or occlude the row).
pub fn drag_area(row: Stateful<Div>, press: &Rc<DragState>) -> Stateful<Div> {
    let (down, moved, up, clicked) = (press.clone(), press.clone(), press.clone(), press.clone());
    row.window_control_area(WindowControlArea::Drag)
        .on_mouse_down(MouseButton::Left, move |_, window, _| {
            down.press(window.default_prevented());
        })
        .on_mouse_up(MouseButton::Left, move |_, _, _| up.release())
        .on_mouse_move(move |event, window, cx| {
            if moved.take_move(event.pressed_button) && !cfg!(target_os = "windows") {
                // Windows moves the window itself through the caption hit test.
                cx.stop_active_drag(window);
                window.start_window_move();
            }
        })
        .on_click(move |event, window, _| {
            if clicked.take_double_click(event.click_count(), event.standard_click()) {
                if cfg!(target_os = "macos") {
                    window.titlebar_double_click();
                } else if cfg!(target_os = "linux") {
                    window.zoom_window();
                }
            }
        })
        .when(cfg!(target_os = "linux"), |row| {
            row.on_mouse_down(MouseButton::Right, |event, window, _| {
                if !window.default_prevented() {
                    window.show_window_menu(event.position)
                }
            })
        })
}

#[derive(Clone, Copy)]
enum Caption {
    Minimize,
    Maximize,
    Close,
}

/// The Windows and Linux caption buttons at the row's end, on the strip
/// colour (`captionColors`). `close` runs the window's close handshake.
pub fn caption_controls(
    theme: Theme,
    labels: &Labels,
    close: impl Fn(&mut Window, &mut App) + 'static,
    window: &Window,
) -> Option<AnyElement> {
    if cfg!(target_os = "macos") {
        return None;
    }
    let controls = window.window_controls();
    let close = Rc::new(close);
    let buttons = [Caption::Minimize, Caption::Maximize, Caption::Close]
        .into_iter()
        .filter(|caption| match caption {
            Caption::Minimize => !cfg!(target_os = "linux") || controls.minimize,
            Caption::Maximize => !cfg!(target_os = "linux") || controls.maximize,
            Caption::Close => true,
        })
        .map(|caption| {
            let maximized = window.is_maximized();
            let (id, icon, label, area) = match caption {
                Caption::Minimize => (
                    "minimize",
                    "ph:minus",
                    &labels.minimize,
                    WindowControlArea::Min,
                ),
                Caption::Maximize if maximized => (
                    "maximize",
                    "ph:copy-simple",
                    &labels.restore,
                    WindowControlArea::Max,
                ),
                Caption::Maximize => (
                    "maximize",
                    "ph:square",
                    &labels.maximize,
                    WindowControlArea::Max,
                ),
                Caption::Close => ("close", "ph:x", &labels.close, WindowControlArea::Close),
            };
            let danger = matches!(caption, Caption::Close);
            let close = close.clone();
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label.clone())
                .occlude()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .w(px(CAPTION_BUTTON))
                .h_full()
                .text_color(theme.text)
                .when(danger, |button| {
                    button.hover(move |style| style.bg(theme.error).text_color(theme.page))
                })
                .when(!danger, |button| {
                    button.hover(move |style| style.bg(theme.subtle_hover))
                })
                // Windows answers these through its caption hit test (`HTCLOSE` and so on).
                .window_control_area(area)
                .when(cfg!(target_os = "linux"), |button| {
                    button
                        .on_mouse_down(MouseButton::Left, |_, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                        })
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            match caption {
                                Caption::Minimize => window.minimize_window(),
                                Caption::Maximize => window.zoom_window(),
                                Caption::Close => close(window, cx),
                            }
                        })
                })
                .child(
                    svg()
                        .path(icon)
                        .size(px(tokens::CONTROL_ICON_XS))
                        .text_color(theme.text),
                )
        });
    Some(
        div()
            .id("caption-controls")
            .flex()
            .h(px(ROW))
            .bg(theme.tab_bar)
            .children(buttons)
            .into_any_element(),
    )
}

/// Stable's `WindowMenuButton`: the application menu at the row's start on
/// Windows and Linux, where no menu bar shows.
/// `open` receives the button's bounds, for the menu to open under it.
pub fn window_menu_button(
    theme: Theme,
    labels: &Labels,
    open: impl Fn(gpui::Bounds<gpui::Pixels>, &mut Window, &mut App) + 'static,
) -> Option<AnyElement> {
    if cfg!(target_os = "macos") {
        return None;
    }
    let bounds = Rc::new(Cell::new(gpui::Bounds::default()));
    let painted = bounds.clone();
    Some(
        div()
            .id("window-menu")
            .relative()
            .role(Role::Button)
            .aria_label(labels.menu.clone())
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .w(px(ROW))
            .h(px(ROW - 1.))
            .text_color(theme.text)
            .hover(move |style| style.bg(theme.subtle_hover))
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(move |_, window, cx| open(bounds.get(), window, cx))
            .child(
                gpui::canvas(move |area, _, _| painted.set(area), |_, _, _, _| {})
                    .absolute()
                    .size_full(),
            )
            .child(
                svg()
                    .path("ph:list")
                    .size(px(tokens::CONTROL_ICON_MD))
                    .text_color(theme.text),
            )
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `titleBarOptions`: the system title bar is the platform's own; the
    /// drawn one hides it, keeps the traffic lights where Stable puts them and
    /// lets the row move the window.
    #[test]
    fn the_setting_chooses_how_the_window_is_built() {
        let system = Frame::System.window_options("Book.pdf".into(), WindowOptions::default());
        let titlebar = system.titlebar.unwrap();
        assert!(!titlebar.appears_transparent);
        assert_eq!(titlebar.title.as_deref(), Some("Book.pdf"));
        assert_eq!(system.window_decorations, Some(WindowDecorations::Server));
        assert!(!system.app_owns_titlebar_drag);

        let drawn = Frame::Drawn.window_options("Book.pdf".into(), WindowOptions::default());
        let titlebar = drawn.titlebar.unwrap();
        assert!(titlebar.appears_transparent);
        assert_eq!(
            titlebar.traffic_light_position,
            Some(point(px(12.), px(11.)))
        );
        assert_eq!(drawn.window_decorations, Some(WindowDecorations::Client));
        assert!(drawn.app_owns_titlebar_drag);
    }

    #[test]
    fn menu_bar_slot_width_joins_the_non_macos_end_reserve() {
        let base_end = px(3. * CAPTION_BUTTON + DRAG_SPACE);
        assert_eq!(reserve_for_platform(false, 3, px(0.)), (px(ROW), base_end));
        assert_eq!(
            reserve_for_platform(false, 3, px(240.)),
            (px(ROW), base_end + px(240.))
        );
        // Negative widths never shrink the caption-button reserve.
        assert_eq!(
            reserve_for_platform(false, 3, px(-20.)),
            (px(ROW), base_end)
        );
        // macOS keeps the system menu bar, so the slot width never changes its reserve.
        assert_eq!(
            reserve_for_platform(true, 0, px(240.)),
            (px(TRAFFIC_LIGHT_SPACE), px(DRAG_SPACE))
        );
        let slot = MenuBarSlot::new(px(-10.), div());
        assert_eq!(slot.width, px(0.));
        let slot = MenuBarSlot::new(px(180.), div());
        assert_eq!(slot.width, px(180.));
    }

    #[test]
    fn drag_state_starts_move_only_from_free_space_press() {
        let state = DragState::default();
        // A press on free space triggers move once on left-button motion.
        state.press(false);
        assert!(state.take_move(Some(MouseButton::Left)));
        assert!(!state.take_move(Some(MouseButton::Left)));

        // Releasing clears any pending move.
        state.press(false);
        state.release();
        assert!(!state.take_move(Some(MouseButton::Left)));

        // A press whose default was prevented by a tab or button never moves or maximizes.
        state.press(true);
        assert!(!state.take_move(Some(MouseButton::Left)));
        assert!(!state.take_double_click(2, true));

        // Double click on free space maximizes once.
        state.press(false);
        assert!(!state.take_double_click(1, true));
        state.press(false);
        assert!(state.take_double_click(2, true));
        assert!(!state.take_double_click(2, true));
    }

    /// A re-render between `MouseDown` and `MouseMove` (for example from a pane
    /// activation notifying the window) must keep the free-space press alive so
    /// the subsequent move still starts the window drag.
    #[gpui::test]
    fn drag_area_preserves_press_across_rerender(cx: &mut gpui::TestAppContext) {
        use gpui::{Context, MouseDownEvent, Render, VisualTestContext, point};

        struct Row {
            drag: Rc<DragState>,
        }

        impl Render for Row {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let drag = self.drag.clone();
                drag_area(
                    div()
                        .id("title-row")
                        .size_full()
                        .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.notify())),
                    &drag,
                )
            }
        }

        let drag = Rc::new(DragState::default());
        let handle = cx.add_window(|_, _| Row { drag: drag.clone() });
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.run_until_parked();

        // Press on free space; the view notifies and re-renders before any motion.
        cx.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: point(px(40.), px(16.)),
            modifiers: Default::default(),
            click_count: 1,
            first_mouse: false,
        });
        cx.refresh().unwrap();
        cx.run_until_parked();

        assert!(drag.take_move(Some(MouseButton::Left)));
        assert!(drag.take_double_click(2, true));
    }
}
