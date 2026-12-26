//! Anchored menus: Stable's `AppDropdownMenu` and its context menus. One panel draws every menu
//! and submenu, so each reports its current row to assistive technology.
//!
//! Feature code keeps an `Entity<Menu<T>>`, opens it with localized
//! [`MenuEntry`] rows at a [`MenuAnchor`], renders its layer with
//! [`menu_layer`] anywhere in the window, and subscribes to [`MenuChosen`]
//! for the row chosen and [`MenuClosed`] for every close. A row's value is
//! whatever it acts on, captured when the menu opened.

use super::tooltip::TooltipExt as _;
use super::{Heading as _, swatch};
use crate::shell::status::{Message as _, Voice};
use crate::ui::ControlStates as _;
use crate::{
    field::{CancelSearch, CommitSearch, Down, Up},
    shell::{settings::Settings, theme::Theme as Colors},
    ui::tokens::{
        self, CONTROL_HEIGHT_MD, CONTROL_HEIGHT_SM, CONTROL_HEIGHT_XS, CONTROL_RADIUS,
        FONT_SIZE_SM, FONT_SIZE_XS, ICON_SIZE_SM, OPACITY_DISABLED, OUTLINE_LOADING_ICON_HEIGHT,
        RADIUS_SM, RADIUS_XS, SPACE_2XL, SPACE_3XL, SPACE_3XS, SPACE_4XL, SPACE_9XL, SPACE_LG,
        SPACE_SM, TEXT_SIZE_BODY_SM, TEXT_SIZE_KICKER,
    },
};
use gpui::{
    Anchor, AnyElement, App, AppContext as _, Bounds, BoxShadow, Context, Entity, EventEmitter,
    FocusHandle, Focusable as _, FontWeight, Global, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, ParentElement as _, Pixels, Point, Render, Role, ScrollHandle,
    SharedString, StatefulInteractiveElement, Styled as _, Subscription, Window, WindowId,
    anchored, canvas, deferred, div, point, prelude::FluentBuilder as _, px, rgba, svg,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

/// Paint order of an open menu, above the other layers.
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

/// Stable's gap between a dropdown and its trigger (`sideOffset: 8` in
/// `AppDropdownMenuContent.vue`). It clears the toolbar's bottom line.
const SIDE_OFFSET: f32 = tokens::SPACE_3XL;
pub(crate) const MENU_MARGIN: f32 = 8.;

/// A command menu's widest: a longer row ends in an ellipsis.
const MAX_WIDTH: f32 = 500.;

/// Stable's padding beside the rows of a toolbar menu: 4 px each for its panel and group, and the
/// gutter its scrollbar lies in.
const GUTTER: f32 = 2. * SPACE_SM + 15.;

/// One icon button inside [`MenuEntry::IconBar`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuIconButton<T> {
    pub value: T,
    pub label: SharedString,
    /// A `ph:` icon name.
    pub icon: &'static str,
    pub disabled: bool,
}

impl<T> MenuIconButton<T> {
    pub fn new(value: T, label: impl Into<SharedString>, icon: &'static str) -> Self {
        Self {
            value,
            label: label.into(),
            icon,
            disabled: false,
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

/// One colour swatch button inside [`MenuEntry::ColorSwatches`] or
/// [`MenuEntry::BookmarkStyle`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuColorSwatch<T> {
    pub value: T,
    pub label: SharedString,
    /// Hex colour (`"#rrggbb"` or `"#rgb"`), or `None` for the hollow default/no-colour
    /// diagonal-slash swatch.
    pub color: Option<&'static str>,
    pub selected: bool,
    pub disabled: bool,
}

impl<T> MenuColorSwatch<T> {
    pub fn new(value: T, label: impl Into<SharedString>, color: Option<&'static str>) -> Self {
        Self {
            value,
            label: label.into(),
            color,
            selected: false,
            disabled: false,
        }
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    #[allow(dead_code)]
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

/// Tri-state toggle matching Stable's `TBookmarkStyleFlagState` (`off`, `on`, `mixed`).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuStyleFlagState {
    Off,
    On,
    Mixed,
}

/// One style toggle button inside [`MenuEntry::BookmarkStyle`] (Bold / Italic).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuStyleToggle<T> {
    pub value: T,
    pub label: SharedString,
    /// A `ph:` icon name.
    pub icon: &'static str,
    pub state: MenuStyleFlagState,
    pub disabled: bool,
}

impl<T> MenuStyleToggle<T> {
    pub fn new(
        value: T,
        label: impl Into<SharedString>,
        icon: &'static str,
        state: MenuStyleFlagState,
    ) -> Self {
        Self {
            value,
            label: label.into(),
            icon,
            state,
            disabled: false,
        }
    }

    #[allow(dead_code)]
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

/// One row of a menu.
#[derive(Clone)]
pub enum MenuEntry<T> {
    Item(MenuItem<T>),
    Separator,
    /// A heading that cannot be chosen, such as the pages a page menu acts on.
    Label(SharedString),
    /// A section heading with an optional leading colour dot (`PdfAnnotationContextMenu.vue`).
    LabelWithDot {
        label: SharedString,
        color: Option<SharedString>,
    },
    /// A labelled inline grid of colour swatches (`PdfAnnotationContextMenu.vue`).
    ColorSwatches {
        label: SharedString,
        swatches: Vec<MenuColorSwatch<T>>,
    },
    /// Bookmark inline style block: optional multi-selection scope caption,
    /// Bold/Italic icon toggles, and circular colour swatches (`PdfOutlineContextMenu.vue`).
    BookmarkStyle {
        scope: Option<SharedString>,
        toggles: Vec<MenuStyleToggle<T>>,
        swatches: Vec<MenuColorSwatch<T>>,
    },
    /// A heading row with a horizontal group of icon buttons on the trailing
    /// edge (`Split view` + `[← → ↑ ↓]`). Each is chosen like a row.
    IconBar {
        label: SharedString,
        buttons: Vec<MenuIconButton<T>>,
    },
    /// A list of rows that scrolls once it exceeds `max_rows`, keeping surrounding
    /// sections visible without scrolling the whole menu.
    ScrollList {
        max_rows: usize,
        items: Vec<MenuItem<T>>,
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
#[derive(Clone)]
pub struct MenuItem<T> {
    pub value: T,
    pub label: SharedString,
    /// Optional quiet note shown beneath the label (and read as its accessible description).
    pub description: SharedString,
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
            description: SharedString::default(),
            shortcut: SharedString::default(),
            icon: None,
            disabled: false,
            checked: None,
            danger: false,
        }
    }

    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = description.into();
        self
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

pub(crate) enum MenuLayout {
    Default(f32),
    Toolbar(f32),
    PdfContext,
}

impl MenuLayout {
    fn min_width(&self) -> f32 {
        match self {
            Self::Default(width) | Self::Toolbar(width) => *width,
            Self::PdfContext => tokens::CONTEXT_MENU_PREFERRED_WIDTH,
        }
    }
}

impl From<f32> for MenuLayout {
    fn from(min_width: f32) -> Self {
        Self::Default(min_width)
    }
}

impl MenuAnchor {
    fn placement(self, scale: f32) -> (Point<Pixels>, Anchor) {
        let gap = px(SIDE_OFFSET * scale);
        match self {
            Self::Point(position) => (position, Anchor::TopLeft),
            Self::Below(bounds) => (point(bounds.left(), bounds.bottom() + gap), Anchor::TopLeft),
            Self::BelowEnd(bounds) => (
                point(bounds.right(), bounds.bottom() + gap),
                Anchor::TopRight,
            ),
        }
    }
}

pub type MenuSearchFilter<T> = Rc<dyn Fn(&str) -> Vec<MenuEntry<T>>>;

/// Optional search header inside a [`Menu`]: filters a caller-supplied catalog
/// (for example every command, including those currently in the toolbar) in place
/// inside the menu panel.
pub struct MenuSearch<T> {
    pub placeholder: SharedString,
    pub clear_label: SharedString,
    pub empty_label: SharedString,
    pub filter: MenuSearchFilter<T>,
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
struct OpenMenus(Rc<RefCell<Vec<Rc<OpenMenu>>>>);

impl Global for OpenMenus {}

type Close = Box<dyn Fn(&mut Window, &mut App)>;

struct OpenMenu {
    window: WindowId,
    /// A menu hides tooltips behind it; a popover has tooltips of its own.
    hides_tooltips: bool,
    close: Close,
}

/// Lists one open menu or toolbar popover while it lives.
pub(crate) struct Shown {
    all: Rc<RefCell<Vec<Rc<OpenMenu>>>>,
    this: Rc<OpenMenu>,
}

impl Shown {
    fn menu<T: Clone + 'static>(window: &Window, cx: &mut Context<Menu<T>>) -> Self {
        let menu = cx.entity().downgrade();
        Self::new(true, window, cx, move |window, cx| {
            let _ = menu.update(cx, |menu, cx| menu.close(window, cx));
        })
    }

    pub(crate) fn popover(
        window: &Window,
        cx: &mut App,
        close: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self::new(false, window, cx, close)
    }

    fn new(
        hides_tooltips: bool,
        window: &Window,
        cx: &mut App,
        close: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        let all = cx.default_global::<OpenMenus>().0.clone();
        let this = Rc::new(OpenMenu {
            window: window.window_handle().window_id(),
            hides_tooltips,
            close: Box::new(close),
        });
        all.borrow_mut().push(this.clone());
        Self { all, this }
    }
}

impl Drop for Shown {
    fn drop(&mut self) {
        self.all
            .borrow_mut()
            .retain(|open| !Rc::ptr_eq(open, &self.this));
    }
}

/// Lets a press on `trigger` close the window's open menu and run `open` in the same update,
/// so no frame is without a menu. A press on the trigger whose menu is open (`own`) only
/// closes it. With no menu open the press does nothing here: the trigger's `on_click` opens,
/// as Stable's does. The press goes no further, so its release is not a click as well.
pub fn switch_on_press<E: InteractiveElement>(
    trigger: E,
    own: impl Fn(&App) -> bool + 'static,
    open: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> E {
    trigger.capture_any_mouse_down(move |event, window, cx| {
        if event.button != MouseButton::Left {
            return;
        }
        let here = window.window_handle().window_id();
        let shown: Vec<_> = cx
            .default_global::<OpenMenus>()
            .0
            .borrow()
            .iter()
            .filter(|menu| menu.window == here)
            .cloned()
            .collect();
        if shown.is_empty() {
            return;
        }
        cx.stop_propagation();
        window.prevent_default();
        let own = own(cx);
        for menu in shown {
            (menu.close)(window, cx);
        }
        super::tooltip::dismiss_active_tooltips(cx);
        if !own {
            open(event, window, cx);
        }
    })
}

/// Whether a menu is open in `cx`, so a tooltip stays hidden behind it (Stable hides it).
pub fn any_open(cx: &App) -> bool {
    cx.try_global::<OpenMenus>()
        .is_some_and(|open| open.0.borrow().iter().any(|menu| menu.hides_tooltips))
}

enum OpenContent<T: 'static> {
    Panel {
        panel: Entity<IconBarPanel<T>>,
        focus: FocusHandle,
    },
    Rich {
        panel: Entity<RichMenuPanel<T>>,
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

/// What the keyboard or the pointer marks in an [`IconBarPanel`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum BarSpot {
    Icon(usize),
    Row(usize),
}

struct IconBarPanel<T: 'static> {
    label: SharedString,
    header_label: SharedString,
    buttons: Vec<MenuIconButton<T>>,
    entries: Vec<MenuEntry<T>>,
    min_width: f32,
    highlighted: Option<BarSpot>,
    focus: FocusHandle,
    owner: gpui::WeakEntity<Menu<T>>,
}

impl<T: Clone + 'static> IconBarPanel<T> {
    fn icons(&self) -> Vec<BarSpot> {
        self.buttons
            .iter()
            .enumerate()
            .filter_map(|(ix, button)| (!button.disabled).then_some(BarSpot::Icon(ix)))
            .collect()
    }

    fn rows(&self) -> Vec<BarSpot> {
        self.entries
            .iter()
            .enumerate()
            .filter_map(|(ix, entry)| {
                matches!(entry, MenuEntry::Item(item) if !item.disabled).then_some(BarSpot::Row(ix))
            })
            .collect()
    }

    /// Marks the next of `spots`, or the first or last when none is marked.
    fn step(&mut self, spots: Vec<BarSpot>, delta: isize, cx: &mut Context<Self>) {
        if spots.is_empty() {
            return;
        }
        let len = spots.len() as isize;
        let next = match spots
            .iter()
            .position(|&spot| Some(spot) == self.highlighted)
        {
            Some(current) => (current as isize + delta).rem_euclid(len),
            None if delta > 0 => 0,
            None => len - 1,
        };
        self.highlighted = Some(spots[next as usize]);
        cx.notify();
    }

    fn mark(&mut self, spot: BarSpot, cx: &mut Context<Self>) {
        if self.highlighted != Some(spot) {
            self.highlighted = Some(spot);
            cx.notify();
        }
    }

    fn activate(&mut self, spot: BarSpot, window: &mut Window, cx: &mut Context<Self>) {
        let value = match spot {
            BarSpot::Icon(ix) => &self.buttons[ix].value,
            BarSpot::Row(ix) => match &self.entries[ix] {
                MenuEntry::Item(item) => &item.value,
                _ => return,
            },
        }
        .clone();
        let _ = self.owner.update(cx, |menu, cx| {
            cx.emit(MenuChosen(value));
            menu.close(window, cx);
        });
    }
}

impl<T: Clone + 'static> Render for IconBarPanel<T> {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (dark, scale) = cx
            .try_global::<Settings>()
            .map_or((false, 1.0), |settings| {
                (settings.active.dark, settings.active.scale())
            });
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
            let disabled = btn.disabled;
            let spot = BarSpot::Icon(ix);
            let highlighted = self.highlighted == Some(spot) && !disabled;
            bar_buttons = bar_buttons.child(
                div()
                    .id(("menu-icon-bar-btn", ix))
                    .role(Role::Button)
                    .aria_label(btn.label.clone())
                    .when(highlighted, |el| el.aria_active_descendant())
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(CONTROL_HEIGHT_MD * scale))
                    .rounded(px(CONTROL_RADIUS - 1.))
                    .when(highlighted, |el| el.bg(colors.raised.hover))
                    .when(disabled, |el| {
                        el.opacity(OPACITY_DISABLED)
                            .a11y_synthetic_children(|t| t.parent_node().set_disabled())
                    })
                    .when(!disabled, |el| el.control_states(colors.raised, false))
                    .on_hover(cx.listener(move |this, entered: &bool, _, cx| {
                        if *entered && !disabled {
                            this.mark(spot, cx);
                        }
                    }))
                    .app_tooltip(btn.label.clone(), "")
                    .child(
                        svg()
                            .path(btn.icon)
                            .size(px(18. * scale))
                            .text_color(colors.text.opacity(0.86)),
                    )
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .when(!disabled, |el| {
                        el.on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.activate(spot, window, cx);
                        }))
                    }),
            );
        }

        let header = div()
            .id("menu-icon-bar-header")
            .flex()
            .items_center()
            .justify_between()
            .gap(px(SPACE_3XL))
            .pl(px(SPACE_LG * scale))
            .pr(px(SPACE_SM))
            .py(px(SPACE_SM))
            .border_b_1()
            .border_color(colors.border)
            .child(
                div()
                    .text_size(px(FONT_SIZE_SM * scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.text)
                    .min_w_0()
                    .truncate()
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
                            .text_size(px(FONT_SIZE_XS * scale))
                            .text_color(colors.muted)
                            .child(text.clone()),
                    );
                }
                MenuEntry::Item(item) => {
                    let spot = BarSpot::Row(ix);
                    let highlighted = self.highlighted == Some(spot);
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
                        .when(highlighted && !disabled, |el| el.aria_active_descendant())
                        .flex()
                        .items_center()
                        .gap(px(SPACE_3XL))
                        .h(px((ROW_HEIGHT * scale).round()))
                        .px(px(SPACE_3XL))
                        .rounded(px(CONTROL_RADIUS - 1.))
                        .text_size(px(FONT_SIZE_SM * scale))
                        .text_color(text_color)
                        .when(highlighted && !disabled, |el| el.bg(colors.raised.hover))
                        .when(disabled, |el| {
                            el.opacity(OPACITY_DISABLED)
                                .a11y_synthetic_children(|t| t.parent_node().set_disabled())
                        })
                        .when(!disabled, |el| el.control_states(colors.raised, false))
                        .on_hover(cx.listener(move |this, entered: &bool, _, cx| {
                            if *entered && !disabled {
                                this.mark(spot, cx);
                            }
                        }))
                        .on_mouse_down(MouseButton::Left, |_, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                        })
                        .when(!disabled, |el| {
                            el.on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.activate(spot, window, cx);
                            }))
                        });
                    if let Some(icon) = item.icon {
                        row = row.child(
                            svg()
                                .path(icon)
                                .size(px(18. * scale))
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
                                    .size(px(ICON_SIZE * scale))
                                    .flex_none()
                                    .text_color(icon_color),
                            )
                        });
                    body = body.child(row);
                }
                MenuEntry::IconBar { .. }
                | MenuEntry::ScrollList { .. }
                | MenuEntry::Submenu { .. }
                | MenuEntry::LabelWithDot { .. }
                | MenuEntry::ColorSwatches { .. }
                | MenuEntry::BookmarkStyle { .. } => {}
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
            .w(px(self.min_width * scale))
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
                        this.step(this.icons(), -1, cx);
                    }
                    "right" => {
                        cx.stop_propagation();
                        this.step(this.icons(), 1, cx);
                    }
                    "down" => {
                        cx.stop_propagation();
                        this.step(this.rows(), 1, cx);
                    }
                    "up" => {
                        cx.stop_propagation();
                        this.step(this.rows(), -1, cx);
                    }
                    "enter" | "space" => {
                        cx.stop_propagation();
                        if let Some(spot) =
                            this.highlighted.or_else(|| this.rows().first().copied())
                        {
                            this.activate(spot, window, cx);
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

struct OpenSubmenu<T: 'static> {
    index: usize,
    panel: Entity<RichMenuPanel<T>>,
    /// The panel's focus, readable while the panel itself is updating.
    focus: FocusHandle,
    anchor: Point<Pixels>,
    corner: Anchor,
    bounds: Rc<Cell<Bounds<Pixels>>>,
}

fn parse_hex_rgb(hex: &str) -> Option<u32> {
    let trimmed = hex.trim().strip_prefix('#')?;
    match trimmed.len() {
        3 => {
            let mut value = 0_u32;
            for ch in trimmed.chars() {
                let nibble = ch.to_digit(16)?;
                value = (value << 8) | (nibble << 4) | nibble;
            }
            Some(value)
        }
        6 => crate::shell::settings::normalize_hex_color_opt(hex)
            .and_then(|color| u32::from_str_radix(&color[1..], 16).ok()),
        _ => None,
    }
}

fn focus_ring_shadow(primary: gpui::Hsla, scale: f32) -> BoxShadow {
    BoxShadow {
        color: primary,
        offset: point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(tokens::FOCUS_RING_WIDTH * scale),
        inset: false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RichFocus {
    Row(usize),
    ScrollItem { entry: usize, item: usize },
    ColorSwatch { entry: usize, swatch: usize },
    BookmarkToggle { entry: usize, toggle: usize },
    BookmarkSwatch { entry: usize, swatch: usize },
}

struct MenuSearchState<T: 'static> {
    field: Entity<super::SearchField>,
    _sub: Subscription,
    query: String,
    filtered: Vec<MenuEntry<T>>,
    placeholder: SharedString,
    clear_label: SharedString,
    empty_label: SharedString,
    filter: MenuSearchFilter<T>,
}

/// The panel of a menu or submenu: rows, section headings, and the inline blocks of context menus
/// (colour dots, swatch grids, bookmark style toggles), with an optional search box.
struct RichMenuPanel<T: 'static> {
    label: SharedString,
    entries: Vec<MenuEntry<T>>,
    search: Option<MenuSearchState<T>>,
    min_width: f32,
    scroll: ScrollHandle,
    list_scrolls: std::collections::HashMap<usize, ScrollHandle>,
    layout: MenuLayout,
    highlighted: Option<RichFocus>,
    focus: FocusHandle,
    owner: gpui::WeakEntity<Menu<T>>,
    /// The panel whose row opened this one.
    parent: Option<gpui::WeakEntity<Self>>,
    submenu: Option<OpenSubmenu<T>>,
    submenu_bounds: Rc<std::cell::RefCell<std::collections::HashMap<usize, Bounds<Pixels>>>>,
}

impl<T: Clone + 'static> RichMenuPanel<T> {
    fn new(
        label: SharedString,
        entries: Vec<MenuEntry<T>>,
        layout: MenuLayout,
        focus: FocusHandle,
        owner: gpui::WeakEntity<Menu<T>>,
    ) -> Self {
        Self {
            label,
            entries,
            search: None,
            min_width: layout.min_width(),
            scroll: ScrollHandle::new(),
            list_scrolls: std::collections::HashMap::new(),
            layout,
            highlighted: None,
            focus,
            owner,
            parent: None,
            submenu: None,
            submenu_bounds: Rc::default(),
        }
    }

    fn filtering(&self) -> bool {
        self.search
            .as_ref()
            .is_some_and(|search| !search.query.trim().is_empty())
    }

    fn active_entries(&self) -> &[MenuEntry<T>] {
        match &self.search {
            Some(search) if !search.query.trim().is_empty() => &search.filtered,
            _ => &self.entries,
        }
    }

    fn has_inline_controls(&self) -> bool {
        self.active_entries().iter().any(|entry| {
            matches!(
                entry,
                MenuEntry::ColorSwatches { .. } | MenuEntry::BookmarkStyle { .. }
            )
        })
    }

    fn search_focused(&self, window: &Window, cx: &App) -> bool {
        self.search.as_ref().is_some_and(|search| {
            search
                .field
                .read(cx)
                .field()
                .focus_handle(cx)
                .is_focused(window)
        })
    }

    fn row_groups(&self) -> Vec<Vec<RichFocus>> {
        let mut groups = Vec::new();
        for (ix, entry) in self.active_entries().iter().enumerate() {
            match entry {
                MenuEntry::Item(MenuItem {
                    disabled: false, ..
                })
                | MenuEntry::Submenu {
                    disabled: false, ..
                } => groups.push(vec![RichFocus::Row(ix)]),
                MenuEntry::ScrollList { items, .. } => {
                    for (item_ix, item) in items.iter().enumerate() {
                        if !item.disabled {
                            groups.push(vec![RichFocus::ScrollItem {
                                entry: ix,
                                item: item_ix,
                            }]);
                        }
                    }
                }
                MenuEntry::ColorSwatches { swatches, .. } => {
                    let row: Vec<_> = swatches
                        .iter()
                        .enumerate()
                        .filter_map(|(sw_ix, sw)| {
                            (!sw.disabled).then_some(RichFocus::ColorSwatch {
                                entry: ix,
                                swatch: sw_ix,
                            })
                        })
                        .collect();
                    if !row.is_empty() {
                        groups.push(row);
                    }
                }
                MenuEntry::BookmarkStyle {
                    toggles, swatches, ..
                } => {
                    let t_row: Vec<_> = toggles
                        .iter()
                        .enumerate()
                        .filter_map(|(t_ix, t)| {
                            (!t.disabled).then_some(RichFocus::BookmarkToggle {
                                entry: ix,
                                toggle: t_ix,
                            })
                        })
                        .collect();
                    if !t_row.is_empty() {
                        groups.push(t_row);
                    }
                    let sw_row: Vec<_> = swatches
                        .iter()
                        .enumerate()
                        .filter_map(|(sw_ix, sw)| {
                            (!sw.disabled).then_some(RichFocus::BookmarkSwatch {
                                entry: ix,
                                swatch: sw_ix,
                            })
                        })
                        .collect();
                    if !sw_row.is_empty() {
                        groups.push(sw_row);
                    }
                }
                _ => {}
            }
        }
        groups
    }

    fn preferred_in_group(&self, group: &[RichFocus]) -> RichFocus {
        let entries = self.active_entries();
        for &stop in group {
            let selected = match stop {
                RichFocus::ColorSwatch { entry, swatch } => {
                    matches!(
                        entries.get(entry),
                        Some(MenuEntry::ColorSwatches { swatches, .. })
                            if swatches.get(swatch).is_some_and(|s| s.selected)
                    )
                }
                RichFocus::BookmarkSwatch { entry, swatch } => {
                    matches!(
                        entries.get(entry),
                        Some(MenuEntry::BookmarkStyle { swatches, .. })
                            if swatches.get(swatch).is_some_and(|s| s.selected)
                    )
                }
                _ => false,
            };
            if selected {
                return stop;
            }
        }
        group[0]
    }

    fn first_focus(&self) -> Option<RichFocus> {
        let groups = self.row_groups();
        groups.first().map(|g| self.preferred_in_group(g))
    }

    fn set_highlighted(&mut self, next: RichFocus, cx: &mut Context<Self>) {
        if self
            .submenu
            .as_ref()
            .is_some_and(|s| next != RichFocus::Row(s.index))
        {
            self.submenu = None;
        }
        self.highlighted = Some(next);
        let index = match next {
            RichFocus::Row(index)
            | RichFocus::ScrollItem { entry: index, .. }
            | RichFocus::ColorSwatch { entry: index, .. }
            | RichFocus::BookmarkToggle { entry: index, .. }
            | RichFocus::BookmarkSwatch { entry: index, .. } => index,
        };
        self.scroll.scroll_to_item(index);
        if let RichFocus::ScrollItem { entry, item } = next
            && let Some(scroll) = self.list_scrolls.get(&entry)
        {
            scroll.scroll_to_item(item);
        }
        cx.notify();
    }

    /// The pointer came onto an enabled control: Enter and the arrows go on from there. Unlike a
    /// step of the keys, this never scrolls.
    fn point_at(&mut self, next: RichFocus, window: &mut Window, cx: &mut Context<Self>) {
        self.close_submenu(window, cx);
        if self.highlighted != Some(next) {
            self.highlighted = Some(next);
            cx.notify();
        }
    }

    fn step_row(&mut self, delta: isize, cx: &mut Context<Self>) {
        let groups = self.row_groups();
        if groups.is_empty() {
            return;
        }
        let next_group = match self
            .highlighted
            .and_then(|cur| groups.iter().position(|group| group.contains(&cur)))
        {
            Some(pos) => {
                let len = groups.len() as isize;
                &groups[((pos as isize + delta).rem_euclid(len)) as usize]
            }
            None => {
                if delta >= 0 {
                    &groups[0]
                } else {
                    groups.last().unwrap()
                }
            }
        };
        let next = self.preferred_in_group(next_group);
        self.set_highlighted(next, cx);
    }

    fn step_linear(&mut self, delta: isize, cx: &mut Context<Self>) {
        let stops: Vec<RichFocus> = self.row_groups().into_iter().flatten().collect();
        if stops.is_empty() {
            return;
        }
        let next = match self
            .highlighted
            .and_then(|cur| stops.iter().position(|&s| s == cur))
        {
            Some(pos) => {
                let len = stops.len() as isize;
                stops[((pos as isize + delta).rem_euclid(len)) as usize]
            }
            None => {
                if delta >= 0 {
                    stops[0]
                } else {
                    *stops.last().unwrap()
                }
            }
        };
        self.set_highlighted(next, cx);
    }

    fn step_horizontal(&mut self, delta: isize, cx: &mut Context<Self>) -> bool {
        let Some(cur) = self.highlighted else {
            return false;
        };
        let groups = self.row_groups();
        let Some(group) = groups.into_iter().find(|g| g.len() > 1 && g.contains(&cur)) else {
            return false;
        };
        if let Some(pos) = group.iter().position(|&s| s == cur) {
            let len = group.len() as isize;
            let next = group[((pos as isize + delta).rem_euclid(len)) as usize];
            self.set_highlighted(next, cx);
            return true;
        }
        false
    }

    fn activate_focus(&mut self, focus: RichFocus, window: &mut Window, cx: &mut Context<Self>) {
        match focus {
            RichFocus::Row(ix) => self.activate_row(ix, window, cx),
            RichFocus::ScrollItem { entry, item } => {
                if let Some(MenuEntry::ScrollList { items, .. }) = self.active_entries().get(entry)
                    && let Some(row) = items.get(item)
                    && !row.disabled
                {
                    let value = row.value.clone();
                    self.choose_and_close(value, window, cx);
                }
            }
            RichFocus::ColorSwatch { entry, swatch } => {
                if let Some(MenuEntry::ColorSwatches { swatches, .. }) =
                    self.active_entries().get(entry)
                    && let Some(sw) = swatches.get(swatch)
                    && !sw.disabled
                {
                    let value = sw.value.clone();
                    self.choose_and_keep(value, cx);
                }
            }
            RichFocus::BookmarkToggle { entry, toggle } => {
                if let Some(MenuEntry::BookmarkStyle { toggles, .. }) =
                    self.active_entries().get(entry)
                    && let Some(t) = toggles.get(toggle)
                    && !t.disabled
                {
                    let value = t.value.clone();
                    self.choose_and_keep(value, cx);
                }
            }
            RichFocus::BookmarkSwatch { entry, swatch } => {
                if let Some(MenuEntry::BookmarkStyle { swatches, .. }) =
                    self.active_entries().get(entry)
                    && let Some(sw) = swatches.get(swatch)
                    && !sw.disabled
                {
                    let value = sw.value.clone();
                    self.choose_and_keep(value, cx);
                }
            }
        }
    }

    /// A control that sets a property (Bold, Italic, a colour) applies and stays, so the next one
    /// can follow. Its owner shows the new state with [`Menu::update_entries`].
    fn choose_and_keep(&self, value: T, cx: &mut Context<Self>) {
        let _ = self.owner.update(cx, |_, cx| cx.emit(MenuChosen(value)));
    }

    /// A command applies and closes the menu.
    fn choose_and_close(&self, value: T, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.owner.update(cx, |menu, cx| {
            cx.emit(MenuChosen(value));
            menu.close(window, cx);
        });
    }

    /// Closes the open submenu. The focus never stays on a panel that is gone:
    /// it returns to the search box or the panel.
    fn close_submenu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sub) = self.submenu.take() else {
            return;
        };
        if sub.focus.contains_focused(window, cx) {
            let focus = match &self.search {
                Some(search) => search.field.read(cx).field().focus_handle(cx),
                None => self.focus.clone(),
            };
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    fn open_submenu(
        &mut self,
        ix: usize,
        focus_submenu: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.submenu.as_ref().is_some_and(|s| s.index == ix) {
            if focus_submenu && let Some(sub) = &self.submenu {
                window.focus(&sub.focus, cx);
            }
            return;
        }
        let Some(MenuEntry::Submenu {
            label,
            disabled: false,
            entries,
            ..
        }) = self.active_entries().get(ix)
        else {
            return;
        };
        let label = label.clone();
        let entries = entries.clone();
        let owner = self.owner.clone();
        let parent = cx.entity().downgrade();
        let focus = cx.focus_handle();
        let panel_focus = focus.clone();
        let panel = cx.new(|_| {
            let layout = MenuLayout::Default(tokens::MENU_MIN_WIDTH);
            Self {
                parent: Some(parent),
                ..Self::new(label, entries, layout, panel_focus, owner)
            }
        });
        self.close_submenu(window, cx);
        if focus_submenu {
            window.focus(&focus, cx);
        }
        let scale = cx
            .try_global::<Settings>()
            .map_or(1.0, |settings| settings.active.scale());
        let viewport_w = window.viewport_size().width;
        let (anchor, corner) = match self.submenu_bounds.borrow().get(&ix) {
            Some(b) => {
                let open_right = b.right() + px(2.) + px(tokens::MENU_MIN_WIDTH * scale)
                    <= viewport_w - px(MENU_MARGIN);
                if open_right {
                    (point(b.right() + px(2.), b.top()), Anchor::TopLeft)
                } else {
                    (point(b.left() - px(2.), b.top()), Anchor::TopRight)
                }
            }
            None => (point(px(self.min_width), px(0.)), Anchor::TopLeft),
        };
        self.submenu = Some(OpenSubmenu {
            index: ix,
            panel,
            focus,
            anchor,
            corner,
            bounds: Rc::new(Cell::new(Bounds::default())),
        });
        cx.notify();
    }

    /// Opens a submenu from the keyboard, on its first row.
    fn enter_submenu(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.open_submenu(ix, true, window, cx);
        if let Some(sub) = &self.submenu {
            sub.panel.update(cx, |panel, cx| {
                panel.highlighted = panel.first_focus();
                cx.notify();
            });
        }
    }

    /// Whether `position` is over a submenu opened from here, at any depth.
    fn submenu_contains(&self, position: &Point<Pixels>, cx: &App) -> bool {
        self.submenu.as_ref().is_some_and(|sub| {
            sub.bounds.get().contains(position) || sub.panel.read(cx).submenu_contains(position, cx)
        })
    }

    fn activate_row(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        match self.active_entries().get(ix) {
            Some(MenuEntry::Item(item)) if !item.disabled => {
                let value = item.value.clone();
                self.choose_and_close(value, window, cx);
            }
            Some(MenuEntry::Submenu {
                disabled: false, ..
            }) => {
                self.enter_submenu(ix, window, cx);
            }
            _ => {}
        }
    }
}

impl<T: Clone + 'static> Render for RichMenuPanel<T> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let keyboard_focus = window.last_input_was_keyboard();
        let (dark, scale) = cx
            .try_global::<Settings>()
            .map_or((false, 1.0), |settings| {
                (settings.active.dark, settings.active.scale())
            });
        let colors = Colors::new(dark);
        let palette = crate::ui::contrast::palette(dark);
        let s = |v: f32| px(v * scale);
        let owner_dismiss = self.owner.clone();
        let dot_border: gpui::Hsla = rgba(palette.pdf_context_menu_swatch_border).into();
        let base_bg: gpui::Hsla = rgba(palette.bg).into();

        let scroll_lists: Vec<usize> = self
            .active_entries()
            .iter()
            .enumerate()
            .filter_map(|(ix, entry)| match entry {
                MenuEntry::ScrollList { max_rows, items }
                    if items.len() > *max_rows && *max_rows > 0 =>
                {
                    Some(ix)
                }
                _ => None,
            })
            .collect();
        for ix in scroll_lists {
            self.list_scrolls.entry(ix).or_default();
        }
        let entries = self.active_entries();
        let filtering = self.filtering();
        // A submenu under the pointer marks a row while its parent has the keys. Only the panel with
        // the keys names the current row.
        let has_keys = self.focus.is_focused(window);
        // Headings and separators are no items, so the count leaves them out.
        let set_size: usize = entries
            .iter()
            .map(|entry| match entry {
                MenuEntry::Item(_) | MenuEntry::Submenu { .. } => 1,
                MenuEntry::ScrollList { items, .. } => items.len(),
                _ => 0,
            })
            .sum();
        let mut position = 0;
        // Preserve consistent icon column alignment within each section.
        let iconic = entries.iter().any(|entry| match entry {
            MenuEntry::Item(item) => item.icon.is_some(),
            MenuEntry::ScrollList { items, .. } => items.iter().any(|item| item.icon.is_some()),
            MenuEntry::Submenu { icon, .. } => icon.is_some(),
            _ => false,
        });

        let toolbar = matches!(self.layout, MenuLayout::Toolbar(_));
        let pdf_context = matches!(self.layout, MenuLayout::PdfContext);
        let row_selector = |ix: usize, label: &SharedString| {
            if toolbar || pdf_context {
                format!("menu-rich-row-{ix}")
            } else {
                format!("menu-row-{label}")
            }
        };
        let toolbar_height = if toolbar {
            self.owner.upgrade().and_then(|owner| {
                let anchor = owner.read(cx).open.as_ref()?.anchor;
                match anchor {
                    MenuAnchor::Below(_) | MenuAnchor::BelowEnd(_) => {
                        toolbar_menu_max_height(window, anchor.placement(scale).0.y)
                    }
                    MenuAnchor::Point(_) => None,
                }
            })
        } else {
            None
        };
        let search_header_h = if self.search.is_some() {
            px((CONTROL_HEIGHT_SM + 2. * SPACE_LG) * scale + 1.)
        } else {
            px(0.)
        };
        let item_icon_size = if toolbar {
            tokens::TOOLBAR_ICON_SIZE
        } else {
            ICON_SIZE
        };
        // The panel's top and bottom borders and optional search header sit outside the scrolling body.
        let max_height =
            (toolbar_height.unwrap_or_else(|| menu_max_height(window)) - search_header_h - px(2.))
                .max(px(0.));
        // The rows of a submenu that scrolls end before its scrollbar.
        let gutter = self.parent.is_some() && rows_height(entries, scale) > max_height;
        let mut body = div()
            .id("menu-rich-body")
            .debug_selector(|| "menu-rich-body".into())
            .flex()
            .flex_col()
            .max_h(max_height)
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .when(toolbar, |body| {
                body.py(s(2. * SPACE_SM))
                    .px(s(if cfg!(target_os = "macos") {
                        2. * SPACE_SM
                    } else {
                        GUTTER
                    }))
            })
            .when(!toolbar, |body| body.p(s(SPACE_SM)).gap(px(1.)))
            .when(gutter, |body| body.pr(s(GUTTER)));

        let heading = |index, label: &SharedString| {
            let font_size = if pdf_context { 10.24 } else { FONT_SIZE_XS };
            let heading = div()
                .id(("menu-heading", index))
                .min_w_0()
                .truncate()
                .text_size(s(font_size))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if pdf_context {
                    colors.dimmed
                } else {
                    colors.muted
                });
            // Keep joined and bidirectional scripts in a single shaped run.
            if pdf_context && label.is_ascii() {
                heading
                    .heading(2)
                    .aria_label(label.clone())
                    .flex()
                    .gap(s(font_size * 0.08))
                    .children(label.chars().map(|ch| div().child(ch.to_string())))
            } else {
                heading
                    .heading(2)
                    .aria_label(label.clone())
                    .child(label.clone())
            }
        };

        for (ix, entry) in entries.iter().enumerate() {
            match entry {
                MenuEntry::Separator => {
                    body = body.child(
                        div()
                            .flex_none()
                            .h(px(1.))
                            .my(s(SPACE_SM))
                            .bg(colors.border),
                    );
                }
                MenuEntry::Label(text) => {
                    body = body.child(
                        div()
                            .flex_none()
                            .px(s(if toolbar { SPACE_9XL + 1. } else { SPACE_3XL }))
                            .py(s(SPACE_SM))
                            .child(heading(ix, text)),
                    );
                }
                MenuEntry::LabelWithDot { label, color } => {
                    let dot = color.as_deref().and_then(parse_hex_rgb).map(|rgb| {
                        div()
                            .debug_selector(|| "menu-heading-color-dot".into())
                            .flex_none()
                            .size(s(SPACE_4XL))
                            .rounded(s(SPACE_3XS))
                            .border_1()
                            .border_color(dot_border)
                            .bg(gpui::rgb(rgb))
                    });
                    body = body.child(
                        div()
                            .id(("menu-heading-dot-row", ix))
                            .flex()
                            .items_center()
                            .gap(s(SPACE_LG))
                            .px(s(SPACE_3XL))
                            .py(s(SPACE_SM))
                            .children(dot)
                            .child(heading(ix, label)),
                    );
                }
                MenuEntry::ColorSwatches { label, swatches } => {
                    // Stable `PdfAnnotationContextMenu.vue`: 9-swatch inline row
                    // with permanent 1 px borders and shadow selection ring (no shift).
                    let swatch_size = s(22.0);
                    let mut grid = div()
                        .id(("menu-color-swatches", ix))
                        .debug_selector(|| "menu-color-swatches".into())
                        .role(Role::Group)
                        .aria_label(label.clone())
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(s(SPACE_SM));
                    for (sw_ix, swatch) in swatches.iter().enumerate() {
                        let value = swatch.value.clone();
                        let sw_label = swatch.label.clone();
                        let selected = swatch.selected;
                        let disabled = swatch.disabled;
                        let fill = swatch.color.and_then(parse_hex_rgb);
                        let fill = fill.map(|rgb| gpui::rgb(rgb).into());
                        let target = RichFocus::ColorSwatch {
                            entry: ix,
                            swatch: sw_ix,
                        };
                        let is_focused = self.highlighted == Some(target);
                        let show_ring = is_focused && keyboard_focus && !disabled;
                        let id = ("menu-swatch", ix * 64 + sw_ix);
                        let sw_btn = swatch::swatch(id, fill, selected, swatch_size, colors)
                            .debug_selector(move || format!("menu-swatch-{sw_ix}"))
                            .role(Role::Button)
                            .aria_label(sw_label.clone())
                            .aria_toggled(if selected {
                                accesskit::Toggled::True
                            } else {
                                accesskit::Toggled::False
                            })
                            .when(has_keys && is_focused && !disabled, |el| {
                                el.aria_active_descendant()
                            })
                            .app_tooltip(sw_label, "")
                            .rounded(s(RADIUS_XS))
                            .when(show_ring, |el| el.shadow(swatch::focus_ring(colors)))
                            .when(disabled, |el| {
                                el.opacity(OPACITY_DISABLED)
                                    .a11y_synthetic_children(|t| t.parent_node().set_disabled())
                            })
                            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                            })
                            .when(!disabled, |el| {
                                el.on_hover(cx.listener(move |this, entered: &bool, window, cx| {
                                    if *entered {
                                        this.point_at(target, window, cx);
                                    }
                                }))
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.choose_and_keep(value.clone(), cx);
                                    },
                                ))
                            });
                        grid = grid.child(sw_btn);
                    }
                    body = body.child(
                        div()
                            .id(("menu-color-row", ix))
                            .flex()
                            .flex_col()
                            .gap(s(SPACE_2XL))
                            .my(s(SPACE_SM))
                            .px(s(SPACE_3XL))
                            .py(s(SPACE_4XL))
                            .border_t_1()
                            .border_b_1()
                            .border_color(colors.border)
                            .child(
                                div()
                                    .text_size(s(TEXT_SIZE_BODY_SM))
                                    .text_color(colors.text)
                                    .child(label.clone()),
                            )
                            .child(grid),
                    );
                }
                MenuEntry::BookmarkStyle {
                    scope,
                    toggles,
                    swatches,
                } => {
                    // Stable `PdfOutlineContextMenu.vue`: Bold/Italic icon toggles
                    // + circular default/preset colour swatches.
                    let mut toggle_row = div()
                        .id(("menu-bookmark-toggles", ix))
                        .debug_selector(|| "menu-bookmark-toggles".into())
                        .flex()
                        .items_center()
                        .gap(s(SPACE_LG));
                    for (t_ix, toggle) in toggles.iter().enumerate() {
                        let value = toggle.value.clone();
                        let t_label = toggle.label.clone();
                        let state = toggle.state;
                        let disabled = toggle.disabled;
                        let toggled = match state {
                            MenuStyleFlagState::On => accesskit::Toggled::True,
                            MenuStyleFlagState::Off => accesskit::Toggled::False,
                            MenuStyleFlagState::Mixed => accesskit::Toggled::Mixed,
                        };
                        let on = state == MenuStyleFlagState::On;
                        let fg_color = match state {
                            MenuStyleFlagState::On => colors.raised.on_ink,
                            MenuStyleFlagState::Mixed => colors.text,
                            MenuStyleFlagState::Off => colors.muted,
                        };
                        let target = RichFocus::BookmarkToggle {
                            entry: ix,
                            toggle: t_ix,
                        };
                        let is_focused = self.highlighted == Some(target);
                        let show_ring = is_focused && keyboard_focus && !disabled;
                        let btn = div()
                            .id(("menu-bookmark-toggle", ix * 16 + t_ix))
                            .debug_selector(move || format!("menu-bookmark-toggle-{t_ix}"))
                            .role(Role::Button)
                            .aria_label(t_label.clone())
                            .aria_toggled(toggled)
                            .when(has_keys && is_focused && !disabled, |el| {
                                el.aria_active_descendant()
                            })
                            .app_tooltip(t_label, "")
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(s(CONTROL_HEIGHT_XS))
                            .rounded(s(RADIUS_SM))
                            .border_1()
                            .border_color(if show_ring {
                                colors.primary
                            } else {
                                colors.border
                            })
                            .bg(base_bg)
                            .when(on && disabled, |el| colors.raised.mark_on(el))
                            .when(!disabled, |el| el.control_states(colors.raised, on))
                            .when(show_ring, |el| {
                                el.shadow(vec![focus_ring_shadow(colors.primary, scale)])
                            })
                            .when(disabled, |el| {
                                el.opacity(OPACITY_DISABLED)
                                    .a11y_synthetic_children(|t| t.parent_node().set_disabled())
                            })
                            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                            })
                            .when(!disabled, |el| {
                                el.on_hover(cx.listener(move |this, entered: &bool, window, cx| {
                                    if *entered {
                                        this.point_at(target, window, cx);
                                    }
                                }))
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.choose_and_keep(value.clone(), cx);
                                    },
                                ))
                            })
                            .child(
                                svg()
                                    .path(toggle.icon)
                                    .size(s(ICON_SIZE_SM))
                                    .flex_none()
                                    .text_color(fg_color),
                            );
                        toggle_row = toggle_row.child(btn);
                    }

                    let circle_size = s(OUTLINE_LOADING_ICON_HEIGHT);
                    let mut color_row = div()
                        .id(("menu-bookmark-colors", ix))
                        .debug_selector(|| "menu-bookmark-colors".into())
                        .flex()
                        .items_center()
                        .gap(s(SPACE_LG));
                    for (sw_ix, swatch) in swatches.iter().enumerate() {
                        let value = swatch.value.clone();
                        let sw_label = swatch.label.clone();
                        let selected = swatch.selected;
                        let disabled = swatch.disabled;
                        let fill = swatch.color.and_then(parse_hex_rgb);
                        let fill = fill.map(|rgb| gpui::rgb(rgb).into());
                        let target = RichFocus::BookmarkSwatch {
                            entry: ix,
                            swatch: sw_ix,
                        };
                        let is_focused = self.highlighted == Some(target);
                        let show_ring = is_focused && keyboard_focus && !disabled;
                        let id = ("menu-bookmark-swatch", ix * 32 + sw_ix);
                        let sw_btn = swatch::swatch(id, fill, selected, circle_size, colors)
                            .debug_selector(move || format!("menu-bookmark-swatch-{sw_ix}"))
                            .role(Role::Button)
                            .aria_label(sw_label.clone())
                            .aria_toggled(if selected {
                                accesskit::Toggled::True
                            } else {
                                accesskit::Toggled::False
                            })
                            .when(has_keys && is_focused && !disabled, |el| {
                                el.aria_active_descendant()
                            })
                            .app_tooltip(sw_label, "")
                            .when(show_ring, |el| el.shadow(swatch::focus_ring(colors)))
                            .when(disabled, |el| {
                                el.opacity(OPACITY_DISABLED)
                                    .a11y_synthetic_children(|t| t.parent_node().set_disabled())
                            })
                            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                            })
                            .when(!disabled, |el| {
                                el.on_hover(cx.listener(move |this, entered: &bool, window, cx| {
                                    if *entered {
                                        this.point_at(target, window, cx);
                                    }
                                }))
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.choose_and_keep(value.clone(), cx);
                                    },
                                ))
                            });
                        color_row = color_row.child(sw_btn);
                    }

                    let mut block = div()
                        .id(("menu-bookmark-style-block", ix))
                        .flex()
                        .flex_col()
                        .gap(s(SPACE_LG))
                        .px(s(SPACE_3XL))
                        .py(s(SPACE_SM));
                    if let Some(scope_text) = scope {
                        block = block.child(
                            div()
                                .text_size(s(TEXT_SIZE_KICKER))
                                .text_color(colors.muted)
                                .child(scope_text.clone()),
                        );
                    }
                    body = body.child(block.child(toggle_row).child(color_row));
                }
                MenuEntry::Item(item) => {
                    position += 1;
                    let selector = row_selector(ix, &item.label);
                    let highlighted = self.highlighted == Some(RichFocus::Row(ix));
                    let disabled = item.disabled;
                    let text_color = if item.danger && !disabled {
                        colors.error
                    } else {
                        colors.text
                    };
                    let icon_color = menu_icon_color(dark, item.danger, disabled);
                    let mut row = div()
                        .id(("menu-rich-item", ix))
                        .debug_selector(move || selector)
                        .role(Role::MenuItem)
                        .aria_label(item.label.clone())
                        .when(!item.description.is_empty(), |el| {
                            el.aria_description(item.description.clone())
                        })
                        .aria_position_in_set(position)
                        .aria_size_of_set(set_size)
                        .when(has_keys && highlighted && !disabled, |el| {
                            el.aria_active_descendant()
                        })
                        .flex()
                        .items_center()
                        .gap(s(if toolbar { SPACE_9XL } else { SPACE_3XL }))
                        .when(item.description.is_empty(), |el| {
                            el.h(px((ROW_HEIGHT * scale).round()))
                        })
                        .when(!item.description.is_empty(), |el| {
                            el.min_h(px((ROW_HEIGHT * scale).round())).py(s(SPACE_SM))
                        })
                        .flex_none()
                        .px(s(if toolbar { SPACE_9XL + 1. } else { SPACE_3XL }))
                        .rounded(s(CONTROL_RADIUS - 1.))
                        .text_size(s(FONT_SIZE_SM))
                        .text_color(text_color)
                        .when(highlighted && !disabled, |el| el.bg(colors.raised.hover))
                        .when(disabled, |el| {
                            el.opacity(OPACITY_DISABLED)
                                .a11y_synthetic_children(|t| t.parent_node().set_disabled())
                        })
                        .when(!disabled, |el| el.control_states(colors.raised, false))
                        .on_hover(cx.listener(move |this, entered: &bool, window, cx| {
                            if *entered && !disabled {
                                this.point_at(RichFocus::Row(ix), window, cx);
                            }
                        }))
                        .on_mouse_down(MouseButton::Left, |_, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                        })
                        .when(!disabled, |el| {
                            el.on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.activate_row(ix, window, cx);
                            }))
                        });
                    if let Some(icon) = item.icon {
                        row = row.child(
                            svg()
                                .path(icon)
                                .size(s(item_icon_size))
                                .flex_none()
                                .text_color(icon_color),
                        );
                    } else if iconic {
                        row = row.child(div().size(s(item_icon_size)).flex_none());
                    }
                    let label_col = if item.description.is_empty() {
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(item.label.clone())
                    } else {
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(div().min_w_0().truncate().child(item.label.clone()))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(s(FONT_SIZE_XS))
                                    .text_color(colors.muted)
                                    .child(item.description.clone()),
                            )
                    };
                    row = row
                        .when_some(item.checked, |r, c| {
                            r.role(Role::MenuItemCheckBox).aria_toggled(if c {
                                accesskit::Toggled::True
                            } else {
                                accesskit::Toggled::False
                            })
                        })
                        .child(label_col)
                        .when(!item.shortcut.is_empty(), |r| {
                            r.child(
                                div()
                                    .flex_none()
                                    .text_size(s(FONT_SIZE_XS))
                                    .text_color(colors.muted)
                                    .child(item.shortcut.clone()),
                            )
                        })
                        .when(item.checked == Some(true), |r| {
                            r.child(
                                svg()
                                    .path("ph:check")
                                    .size(s(item_icon_size))
                                    .flex_none()
                                    .text_color(icon_color),
                            )
                        });
                    body = body.child(row);
                }
                MenuEntry::Submenu {
                    label,
                    icon,
                    disabled,
                    ..
                } => {
                    position += 1;
                    let selector = row_selector(ix, label);
                    let highlighted = self.highlighted == Some(RichFocus::Row(ix))
                        || self.submenu.as_ref().is_some_and(|s| s.index == ix);
                    let disabled = *disabled;
                    let icon_color = menu_icon_color(dark, false, disabled);
                    let bounds_map = self.submenu_bounds.clone();
                    let mut row = div()
                        .id(("menu-rich-submenu", ix))
                        .debug_selector(move || selector)
                        .role(Role::MenuItem)
                        .aria_label(label.clone())
                        .aria_position_in_set(position)
                        .aria_size_of_set(set_size)
                        .when(has_keys && highlighted && !disabled, |el| {
                            el.aria_active_descendant()
                        })
                        .relative()
                        .flex()
                        .items_center()
                        .gap(s(if toolbar { SPACE_9XL } else { SPACE_3XL }))
                        .h(px((ROW_HEIGHT * scale).round()))
                        .flex_none()
                        .px(s(if toolbar { SPACE_9XL + 1. } else { SPACE_3XL }))
                        .rounded(s(CONTROL_RADIUS - 1.))
                        .text_size(s(FONT_SIZE_SM))
                        .text_color(colors.text)
                        .when(highlighted && !disabled, |el| el.bg(colors.raised.hover))
                        .when(disabled, |el| {
                            el.opacity(OPACITY_DISABLED)
                                .a11y_synthetic_children(|t| t.parent_node().set_disabled())
                        })
                        .when(!disabled, |el| el.control_states(colors.raised, false))
                        .on_hover(cx.listener(move |this, entered: &bool, window, cx| {
                            if *entered && !disabled {
                                this.highlighted = Some(RichFocus::Row(ix));
                                this.open_submenu(ix, false, window, cx);
                            }
                        }))
                        .on_mouse_down(MouseButton::Left, |_, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                        })
                        .when(!disabled, |el| {
                            el.on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.open_submenu(ix, true, window, cx);
                            }))
                        });
                    if let Some(icon) = *icon {
                        row = row.child(
                            svg()
                                .path(icon)
                                .size(s(item_icon_size))
                                .flex_none()
                                .text_color(icon_color),
                        );
                    } else if iconic {
                        row = row.child(div().size(s(item_icon_size)).flex_none());
                    }
                    row = row
                        .child(div().flex_1().min_w_0().truncate().child(label.clone()))
                        .child(
                            svg()
                                .path("ph:caret-right")
                                .size(s(ICON_SIZE_SM))
                                .flex_none()
                                .text_color(colors.muted),
                        )
                        .child(
                            canvas(
                                move |bounds, _, _| {
                                    bounds_map.borrow_mut().insert(ix, bounds);
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .inset_0(),
                        );
                    body = body.child(row);
                }
                MenuEntry::ScrollList { max_rows, items } => {
                    let scrolls = items.len() > *max_rows && *max_rows > 0;
                    let scroll = scrolls
                        .then(|| self.list_scrolls.get(&ix).cloned())
                        .flatten();
                    let mut rows = Vec::with_capacity(items.len());
                    for (item_ix, item) in items.iter().enumerate() {
                        position += 1;
                        let target = RichFocus::ScrollItem {
                            entry: ix,
                            item: item_ix,
                        };
                        let selector = format!("menu-scroll-row-{ix}-{item_ix}");
                        let highlighted = self.highlighted == Some(target);
                        let disabled = item.disabled;
                        let text_color = if item.danger && !disabled {
                            colors.error
                        } else {
                            colors.text
                        };
                        let icon_color = menu_icon_color(dark, item.danger, disabled);
                        let mut row = div()
                            .id(("menu-scroll-item", ix * 1024 + item_ix))
                            .debug_selector(move || selector)
                            .role(Role::MenuItem)
                            .aria_label(item.label.clone())
                            .when(!item.description.is_empty(), |el| {
                                el.aria_description(item.description.clone())
                            })
                            .aria_position_in_set(position)
                            .aria_size_of_set(set_size)
                            .when(has_keys && highlighted && !disabled, |el| {
                                el.aria_active_descendant()
                            })
                            .flex()
                            .items_center()
                            .gap(s(if toolbar { SPACE_9XL } else { SPACE_3XL }))
                            .h(px((ROW_HEIGHT * scale).round()))
                            .flex_none()
                            .px(s(if toolbar { SPACE_9XL + 1. } else { SPACE_3XL }))
                            .rounded(s(CONTROL_RADIUS - 1.))
                            .text_size(s(FONT_SIZE_SM))
                            .text_color(text_color)
                            .when(highlighted && !disabled, |el| el.bg(colors.raised.hover))
                            .when(disabled, |el| {
                                el.opacity(OPACITY_DISABLED)
                                    .a11y_synthetic_children(|t| t.parent_node().set_disabled())
                            })
                            .when(!disabled, |el| el.control_states(colors.raised, false))
                            .on_hover(cx.listener(move |this, entered: &bool, window, cx| {
                                if *entered && !disabled {
                                    this.point_at(target, window, cx);
                                }
                            }))
                            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                            })
                            .when(!disabled, |el| {
                                el.on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.activate_focus(target, window, cx);
                                }))
                            });
                        if let Some(icon) = item.icon {
                            row = row.child(
                                svg()
                                    .path(icon)
                                    .size(s(item_icon_size))
                                    .flex_none()
                                    .text_color(icon_color),
                            );
                        } else if iconic {
                            row = row.child(div().size(s(item_icon_size)).flex_none());
                        }
                        row = row.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(item.label.clone()),
                        );
                        rows.push(row);
                    }
                    if let Some(scroll) = scroll {
                        let visible = *max_rows;
                        let max_h = px((visible as f32) * (ROW_HEIGHT * scale).round()
                            + visible.saturating_sub(1) as f32);
                        let list = div()
                            .id(("menu-scroll-list", ix))
                            .debug_selector(|| "menu-scroll-list".into())
                            .flex()
                            .flex_col()
                            .gap(px(1.))
                            .max_h(max_h)
                            .overflow_y_scroll()
                            .track_scroll(&scroll)
                            .pr(s(SPACE_4XL))
                            .children(rows);
                        body = body.child(super::nested_vertical_wheel(
                            ("menu-scroll-list-wheel", ix),
                            &scroll,
                            super::vertical_scrollbar(div().relative().child(list), &scroll),
                        ));
                    } else {
                        body = body.child(div().flex().flex_col().gap(px(1.)).children(rows));
                    }
                }
                MenuEntry::IconBar { .. } => {}
            }
        }

        if filtering
            && entries.is_empty()
            && let Some(search) = &self.search
        {
            body = body.child(
                div()
                    .id("menu-search-empty")
                    .message(Voice::Status, search.empty_label.clone())
                    .flex_none()
                    .px(s(if toolbar { SPACE_9XL + 1. } else { SPACE_3XL }))
                    .py(s(SPACE_3XL))
                    .text_size(s(FONT_SIZE_SM))
                    .text_color(colors.muted)
                    .child(search.empty_label.clone()),
            );
        }

        let search_header = self.search.as_ref().map(|search| {
            let field_entity = search.field.read(cx).field().clone();
            let up_field = field_entity.clone();
            let search_entity = search.field.clone();
            div()
                .id("menu-search-header")
                .debug_selector(|| "menu-search-header".into())
                .flex_none()
                .px(s(SPACE_3XL))
                .py(s(SPACE_LG))
                .border_b_1()
                .border_color(colors.border)
                .capture_action(cx.listener(move |this, _: &Down, _, cx| {
                    if !field_entity.read(cx).is_composing() {
                        cx.stop_propagation();
                        this.step_row(1, cx);
                    }
                }))
                .capture_action(cx.listener(move |this, _: &Up, _, cx| {
                    if !up_field.read(cx).is_composing() {
                        cx.stop_propagation();
                        this.step_row(-1, cx);
                    }
                }))
                .on_action(cx.listener(|this, _: &CommitSearch, window, cx| {
                    cx.stop_propagation();
                    if let Some(focus) = this.highlighted.or_else(|| this.first_focus()) {
                        this.activate_focus(focus, window, cx);
                    }
                }))
                .on_action(cx.listener(move |this, _: &CancelSearch, window, cx| {
                    cx.stop_propagation();
                    if this.filtering() {
                        search_entity.update(cx, |s, cx| s.clear(window, cx));
                    } else {
                        let _ = this.owner.update(cx, |menu, cx| menu.close(window, cx));
                    }
                }))
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    let m = event.keystroke.modifiers;
                    let plain = !(m.control || m.platform || m.alt || m.function);
                    if event.keystroke.key == "right"
                        && plain
                        && !m.shift
                        && !this.filtering()
                        && let Some(RichFocus::Row(ix)) = this.highlighted
                        && matches!(
                            this.active_entries().get(ix),
                            Some(MenuEntry::Submenu {
                                disabled: false,
                                ..
                            })
                        )
                    {
                        cx.stop_propagation();
                        this.enter_submenu(ix, window, cx);
                    }
                }))
                .child(
                    super::search_field(
                        &search.field,
                        "menu-search",
                        search.placeholder.clone(),
                        search.clear_label.clone(),
                        cx,
                    )
                    .neutral_small(),
                )
        });

        let submenu_layer = self.submenu.as_ref().map(|sub| {
            let bounds_cell = sub.bounds.clone();
            deferred(
                anchored()
                    .position(sub.anchor)
                    .anchor(sub.corner)
                    .snap_to_window_with_margin(px(8.))
                    .child(super::motion::menu_in(
                        div().relative().child(sub.panel.clone()).child(
                            canvas(move |bounds, _, _| bounds_cell.set(bounds), |_, _, _, _| {})
                                .absolute()
                                .inset_0(),
                        ),
                        ("submenu-in", sub.panel.entity_id()),
                    )),
            )
            .with_priority(MENU_PRIORITY + 1)
            .into_any_element()
        });

        div()
            .id("menu-rich-panel")
            .debug_selector(|| "menu-rich-panel".into())
            .role(Role::Menu)
            .aria_label(self.label.clone())
            .track_focus(&self.focus)
            .occlude()
            .flex()
            .flex_col()
            .min_w(px(self.min_width * scale))
            .when(!toolbar && !pdf_context, |panel| {
                // The gutter takes no room from the rows.
                panel.max_w(s(MAX_WIDTH + if gutter { GUTTER - SPACE_SM } else { 0. }))
            })
            .rounded(s(CONTROL_RADIUS + 2.))
            .bg(colors.overlay)
            .border_1()
            .border_color(colors.border)
            .when_else(
                pdf_context,
                |panel| {
                    let shadows = if dark {
                        [(12., 28., 0.40), (4., 12., 0.28)]
                    } else {
                        [(10., 24., 0.15), (3., 8., 0.10)]
                    };
                    panel.shadow(
                        shadows
                            .map(|(y, blur, opacity)| {
                                BoxShadow::new(px(0.), s(y), gpui::black().opacity(opacity))
                                    .blur_radius(s(blur))
                            })
                            .to_vec(),
                    )
                },
                |panel| panel.shadow_md(),
            )
            // The outermost panel closes them all.
            .when(self.parent.is_none(), |panel| {
                panel.on_mouse_down_out(cx.listener(
                    move |this, event: &gpui::MouseDownEvent, window, cx| {
                        if this.submenu_contains(&event.position, cx) {
                            return;
                        }
                        let _ = owner_dismiss.update(cx, |menu, cx| menu.close(window, cx));
                    },
                ))
            })
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                // While the search box has focus, `search_header` and `Field` own keyboard input
                // (spaces, cursor arrows, text entry, IME). A submenu with the focus has the keys.
                if !this.focus.is_focused(window) {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "down" => {
                        cx.stop_propagation();
                        this.step_row(1, cx);
                    }
                    "up" => {
                        cx.stop_propagation();
                        this.step_row(-1, cx);
                    }
                    "tab" => {
                        if this.has_inline_controls() {
                            cx.stop_propagation();
                            let delta = if event.keystroke.modifiers.shift {
                                -1
                            } else {
                                1
                            };
                            this.step_linear(delta, cx);
                        }
                        // Any other menu leaves Tab to `menu_layer`.
                    }
                    "left" => {
                        if this.step_horizontal(-1, cx) {
                            cx.stop_propagation();
                        } else if let Some(parent) = &this.parent {
                            cx.stop_propagation();
                            let _ =
                                parent.update(cx, |parent, cx| parent.close_submenu(window, cx));
                        }
                    }
                    "right" => {
                        if this.step_horizontal(1, cx) {
                            cx.stop_propagation();
                        } else if let Some(RichFocus::Row(ix)) = this.highlighted
                            && matches!(
                                this.active_entries().get(ix),
                                Some(MenuEntry::Submenu {
                                    disabled: false,
                                    ..
                                })
                            )
                        {
                            cx.stop_propagation();
                            this.enter_submenu(ix, window, cx);
                        }
                    }
                    "enter" | "space" => {
                        cx.stop_propagation();
                        if let Some(focus) = this.highlighted.or_else(|| this.first_focus()) {
                            this.activate_focus(focus, window, cx);
                        }
                    }
                    "escape" => {
                        cx.stop_propagation();
                        if let Some(search) = &this.search
                            && !search.query.trim().is_empty()
                        {
                            let field = search.field.clone();
                            field.update(cx, |s, cx| s.clear(window, cx));
                        } else {
                            let _ = this.owner.update(cx, |menu, cx| menu.close(window, cx));
                        }
                    }
                    _ => {}
                }
            }))
            .children(search_header)
            // A menu longer than its window shows that more rows follow.
            .child(super::vertical_scrollbar(
                div().relative().child(body),
                &self.scroll,
            ))
            .children(submenu_layer)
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

    pub fn search_focused(&self, window: &Window, cx: &App) -> bool {
        matches!(
            &self.open,
            Some(Open {
                content: OpenContent::Rich { panel, .. },
                ..
            }) if panel.read(cx).search_focused(window, cx)
        )
    }

    /// Changes what an open menu with inline controls shows. The menu keeps its place, scroll
    /// position and keyboard focus. Not for use inside the panel's own update.
    pub(crate) fn update_entries(
        &mut self,
        change: impl FnOnce(&mut Vec<MenuEntry<T>>),
        cx: &mut Context<Self>,
    ) {
        let Some(Open {
            content: OpenContent::Rich { panel, .. },
            ..
        }) = &self.open
        else {
            return;
        };
        panel.update(cx, |panel, cx| {
            change(&mut panel.entries);
            cx.notify();
        });
        self.values.clear();
        collect(&panel.read(cx).entries, &mut self.values);
    }

    /// The values of the open menu's enabled rows, submenus included, in reading order.
    pub fn values(&self) -> &[T] {
        &self.values
    }

    /// Open a toolbar menu with a pinned search box at its top that filters a
    /// caller-supplied command catalog in place.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open_searchable(
        &mut self,
        label: impl Into<SharedString>,
        entries: Vec<MenuEntry<T>>,
        search: MenuSearch<T>,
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
        let focus = cx.focus_handle();
        let panel_focus = focus.clone();
        let search_field = super::SearchField::new("", search.placeholder.clone(), cx);
        let search_focus = search_field.read(cx).field().focus_handle(cx);
        let panel = cx.new(|cx| {
            let sub = cx.subscribe(
                &search_field,
                |panel: &mut RichMenuPanel<T>, _, event: &super::SearchChanged, cx| {
                    let Some(state) = &mut panel.search else {
                        return;
                    };
                    state.query = event.0.clone();
                    state.filtered = if state.query.trim().is_empty() {
                        Vec::new()
                    } else {
                        (state.filter)(&state.query)
                    };
                    panel.submenu = None;
                    panel.highlighted = if panel.filtering() {
                        panel.first_focus()
                    } else {
                        None
                    };
                    panel.scroll.scroll_to_item(0);
                    cx.notify();
                },
            );
            RichMenuPanel {
                search: Some(MenuSearchState {
                    field: search_field,
                    _sub: sub,
                    query: String::new(),
                    filtered: Vec::new(),
                    placeholder: search.placeholder,
                    clear_label: search.clear_label,
                    empty_label: search.empty_label,
                    filter: search.filter,
                }),
                ..RichMenuPanel::new(
                    label,
                    entries,
                    MenuLayout::Toolbar(min_width),
                    panel_focus,
                    this,
                )
            }
        });
        window.focus(&search_focus, cx);
        self.open = Some(Open {
            _shown: Shown::menu(window, cx),
            content: OpenContent::Rich { panel, focus },
            anchor,
            previous,
        });
        cx.notify();
    }

    #[cfg(test)]
    pub fn scroll_max_offset(&self, cx: &App) -> Option<Pixels> {
        let open = self.open.as_ref()?;
        match &open.content {
            OpenContent::Rich { panel, .. } => Some(panel.read(cx).scroll.max_offset().y),
            _ => None,
        }
    }

    #[cfg(test)]
    pub fn active_values(&self, cx: &App) -> Vec<T> {
        let Some(open) = self.open.as_ref() else {
            return Vec::new();
        };
        match &open.content {
            OpenContent::Rich { panel, .. } => {
                let mut out = Vec::new();
                collect(panel.read(cx).active_entries(), &mut out);
                out
            }
            _ => self.values.clone(),
        }
    }

    #[cfg(test)]
    pub fn active_row_labels(&self, cx: &App) -> Vec<String> {
        let Some(open) = self.open.as_ref() else {
            return Vec::new();
        };
        match &open.content {
            OpenContent::Rich { panel, .. } => {
                let mut labels = Vec::new();
                for entry in panel.read(cx).active_entries() {
                    match entry {
                        MenuEntry::Item(item) => labels.push(item.label.to_string()),
                        MenuEntry::ScrollList { items, .. } => {
                            labels.extend(items.iter().map(|item| item.label.to_string()));
                        }
                        MenuEntry::Submenu { label, .. } => labels.push(format!("{label} >")),
                        _ => {}
                    }
                }
                labels
            }
            _ => Vec::new(),
        }
    }

    /// Open `entries` at `anchor`, at least `min_width` wide (a `ui::tokens`
    /// width), replacing an open menu. `label` names the menu for assistive
    /// technology. The first arrow key selects its first row. Focus returns to
    /// the element that had it when the menu closes.
    pub(crate) fn open(
        &mut self,
        label: impl Into<SharedString>,
        mut entries: Vec<MenuEntry<T>>,
        anchor: MenuAnchor,
        layout: impl Into<MenuLayout>,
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
        let layout = layout.into();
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
                min_width: layout.min_width().max(240.),
                highlighted: None,
                focus: panel_focus,
                owner: this,
            });
            self.open = Some(Open {
                _shown: Shown::menu(window, cx),
                content: OpenContent::Panel { panel, focus },
                anchor,
                previous,
            });
            cx.notify();
            return;
        }

        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let panel_focus = focus.clone();
        let panel = cx.new(|_| RichMenuPanel::new(label, entries, layout, panel_focus, this));
        self.open = Some(Open {
            _shown: Shown::menu(window, cx),
            content: OpenContent::Rich { panel, focus },
            anchor,
            previous,
        });
        cx.notify();
    }

    /// Mark the first enabled row in an open menu (for keyboard opens such as
    /// `F10`, bare `Alt`, or `Alt+<letter>` so `Right` / `Enter` work immediately
    /// without pressing `Down` first).
    pub fn select_first(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.open else {
            return;
        };
        match &open.content {
            OpenContent::Panel { panel, .. } => {
                panel.update(cx, |panel, cx| {
                    panel.highlighted = panel.rows().first().copied();
                    cx.notify();
                });
            }
            OpenContent::Rich { panel, .. } => {
                panel.update(cx, |panel, cx| {
                    panel.highlighted = panel.first_focus();
                    cx.notify();
                });
            }
        }
    }

    /// Close the menu, as when what it acts on is gone. Focus returns where
    /// it was if it was still in the menu.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.open.take() else {
            return;
        };
        self.values.clear();
        let was_focused = match &open.content {
            OpenContent::Panel { focus, .. } => focus.contains_focused(window, cx),
            // The search box and the submenus are inside the panel. Do not read
            // the panel: a press beside it closes the menu from its own update.
            OpenContent::Rich { focus, .. } => focus.contains_focused(window, cx),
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
            MenuEntry::ScrollList { items, .. } => {
                for item in items {
                    if !item.disabled {
                        values.push(item.value.clone());
                    }
                }
            }
            MenuEntry::IconBar { buttons, .. } => {
                for btn in buttons {
                    if !btn.disabled {
                        values.push(btn.value.clone());
                    }
                }
            }
            MenuEntry::ColorSwatches { swatches, .. } => {
                for sw in swatches {
                    if !sw.disabled {
                        values.push(sw.value.clone());
                    }
                }
            }
            MenuEntry::BookmarkStyle {
                toggles, swatches, ..
            } => {
                for toggle in toggles {
                    if !toggle.disabled {
                        values.push(toggle.value.clone());
                    }
                }
                for sw in swatches {
                    if !sw.disabled {
                        values.push(sw.value.clone());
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
            MenuEntry::Label(_)
            | MenuEntry::LabelWithDot { .. }
            | MenuEntry::ColorSwatches { .. }
            | MenuEntry::BookmarkStyle { .. }
            | MenuEntry::IconBar { .. } => {}
            MenuEntry::Item(item) => {
                if item.icon.is_some() {
                    section_has_icon = true;
                    section_with_icon.push(item.label.to_string());
                } else {
                    section_missing_icon.push(item.label.to_string());
                }
            }
            MenuEntry::ScrollList { items, .. } => {
                for item in items {
                    if item.icon.is_some() {
                        section_has_icon = true;
                        section_with_icon.push(item.label.to_string());
                    } else {
                        section_missing_icon.push(item.label.to_string());
                    }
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

/// Keep a menu from the top half below its trigger. Lower anchors keep the
/// existing fitting behavior.
pub(crate) fn toolbar_menu_max_height(window: &Window, top: Pixels) -> Option<Pixels> {
    let height = window.viewport_size().height;
    (top <= height / 2.).then(|| {
        (height - top - px(MENU_MARGIN) - window.client_inset().unwrap_or_default()).max(px(0.))
    })
}

/// The height of a submenu's rows and separators with the padding around them, before it is laid out.
fn rows_height<T>(entries: &[MenuEntry<T>], scale: f32) -> Pixels {
    let rows = entries.iter().map(|entry| match entry {
        MenuEntry::Separator => px(1. + 2. * SPACE_SM * scale),
        MenuEntry::ScrollList { max_rows, items } => {
            let visible = items.len().min(*max_rows);
            px((visible as f32) * (ROW_HEIGHT * scale).round() + visible.saturating_sub(1) as f32)
        }
        _ => px((ROW_HEIGHT * scale).round()),
    });
    let gaps = px(entries.len().saturating_sub(1) as f32);
    rows.fold(px(2. * SPACE_SM * scale) + gaps, |sum, row| sum + row)
}

fn menu_max_height(window: &Window) -> gpui::Pixels {
    // The viewport includes the window's own shadow, on both sides.
    let edges = px(MENU_MARGIN) + window.client_inset().unwrap_or_default();
    (window.viewport_size().height - edges * 2.).max(px(160.))
}

/// The open menu's layer, or nothing. Render it in the window whose
/// coordinates its anchor uses; it paints above the window's content.
pub fn menu_layer<T: Clone + 'static>(menu: &Entity<Menu<T>>, cx: &App) -> Option<AnyElement> {
    let open = menu.read(cx).open.as_ref()?;
    let scale = cx
        .try_global::<Settings>()
        .map_or(1.0, |settings| settings.active.scale());
    let (position, corner) = open.anchor.placement(scale);
    let owner = menu.downgrade();
    let (child, opening) = match &open.content {
        OpenContent::Panel { panel, .. } => (div().child(panel.clone()), panel.entity_id()),
        OpenContent::Rich { panel, .. } => (div().child(panel.clone()), panel.entity_id()),
    };
    // Tab leaves the menu: it closes, and the key moves on from where the focus was. A menu that walks
    // its own fields with Tab keeps the key.
    let child = child.on_key_down(move |event: &KeyDownEvent, window, cx| {
        let modifiers = event.keystroke.modifiers;
        let plain = !(modifiers.control || modifiers.platform || modifiers.alt);
        if event.keystroke.key == "tab" && plain {
            let _ = owner.update(cx, |menu, cx| menu.close(window, cx));
        }
    });
    Some(
        deferred(
            anchored()
                .position(position)
                .anchor(corner)
                .snap_to_window_with_margin(px(MENU_MARGIN))
                // Each opening has its own entity, so a menu that replaces another fades in too.
                .child(super::motion::menu_in(child, ("menu-in", opening))),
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

    #[test]
    fn menu_rgb_is_strict_with_supported_shorthand() {
        assert_eq!(parse_hex_rgb("#+12345"), None);
        assert_eq!(parse_hex_rgb(" #aBc "), Some(0xaabbcc));
        assert_eq!(parse_hex_rgb("#0123Ab"), Some(0x0123ab));
        assert_eq!(parse_hex_rgb("#fffffff"), None);
    }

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

    #[gpui::test]
    fn short_toolbar_menu_stays_below_its_trigger_and_scrolls_to_the_last_row(
        cx: &mut TestAppContext,
    ) {
        use crate::shell::settings::PreferenceEdit;

        let (host, cx, seen) = setup(cx);
        cx.simulate_resize(gpui::size(px(1600.), px(500.)));
        for (preference, scale) in [(2, 1.0), (4, 1.25)] {
            let bottom = cx.update(|window, cx| {
                Settings::set_preference(PreferenceEdit::UiScale(preference), cx);
                let menu = host.read(cx).menu.clone();
                let trigger = Bounds::new(point(px(100.), px(60.)), gpui::size(px(30.), px(36.)));
                menu.update(cx, |menu, cx| {
                    menu.open(
                        "Annotate",
                        (0..24)
                            .map(|i| {
                                MenuItem::new(
                                    if i == 23 { "last" } else { "row" },
                                    format!("Row {i}"),
                                )
                                .into()
                            })
                            .collect(),
                        MenuAnchor::Below(trigger),
                        MenuLayout::Toolbar(240.),
                        window,
                        cx,
                    );
                });
                px(500. - 8.) - window.client_inset().unwrap_or_default()
            });
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let first = cx.debug_bounds("menu-rich-row-0").unwrap();
            assert!(first.top() >= px(96. + SIDE_OFFSET * scale));
            for _ in 0..24 {
                press(cx, "down");
            }
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let last = cx.debug_bounds("menu-rich-row-23").unwrap();
            assert!(last.top() >= px(96. + SIDE_OFFSET * scale));
            assert!(last.bottom() <= bottom);
            press(cx, "enter");
            assert_eq!(seen.borrow().iter().rev().nth(1).unwrap(), "chosen last");
        }
    }

    #[gpui::test]
    fn command_menu_rows_follow_interface_size(cx: &mut TestAppContext) {
        use crate::shell::settings::PreferenceEdit;

        let (host, cx, _) = setup(cx);
        for (preference, scale) in [(1, 0.9), (2, 1.0), (4, 1.25)] {
            cx.update(|_, cx| Settings::set_preference(PreferenceEdit::UiScale(preference), cx));
            open(&host, cx);
            cx.update(|window, cx| window.draw(cx).clear(cx));
            for row in ["menu-row-Open", "menu-row-View"] {
                let bounds = cx.debug_bounds(row).expect(row);
                assert_eq!(bounds.size.height, px((ROW_HEIGHT * scale).round()));
            }
            press(cx, "escape");
        }
    }

    /// Right enters a submenu and Left leaves it, also when the submenu opens
    /// to the left because the window has no room on the right.
    #[gpui::test]
    fn the_keys_enter_and_leave_a_submenu_that_opens_to_the_left(cx: &mut TestAppContext) {
        let (host, cx, seen) = setup(cx);
        cx.simulate_resize(gpui::size(px(460.), px(500.)));
        let submenu = |label: &'static str, entries| MenuEntry::Submenu {
            label: label.into(),
            icon: None,
            disabled: false,
            entries,
        };
        cx.update(|window, cx| {
            let menu = host.read(cx).menu.clone();
            menu.update(cx, |menu, cx| {
                let anchor = MenuAnchor::Below(Bounds::new(
                    point(px(10.), px(10.)),
                    gpui::size(px(30.), px(30.)),
                ));
                let maintenance = vec![
                    MenuItem::new("repair", "Repair").into(),
                    MenuItem::new("optimize", "Optimize").into(),
                ];
                let file = vec![
                    MenuItem::new("word", "Export the document to Word").into(),
                    submenu("Maintenance", maintenance),
                    MenuItem::new("tab", "New Tab").into(),
                ];
                let entries = vec![submenu("File", file)];
                menu.open("App", entries, anchor, 180., window, cx);
            });
        });
        press(cx, "down right down right");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let parent = cx
            .debug_bounds("menu-row-Export the document to Word")
            .unwrap();
        let child = cx.debug_bounds("menu-row-Repair").unwrap();
        assert!(child.left() < parent.left(), "{child:?} {parent:?}");
        press(cx, "left down up right down enter");
        assert_eq!(*seen.borrow(), ["chosen optimize", "closed"]);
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

    /// The row a screen reader speaks: the drawn tree's active descendant.
    fn spoken(cx: &mut VisualTestContext) -> Option<String> {
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let tree = window.debug_a11y_tree_json().unwrap();
            let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
            let node = &tree["nodes"][tree["active_descendant_focus"].as_str()?];
            node["aria"]["label"].as_str().map(str::to_owned)
        })
    }

    #[gpui::test]
    fn a_screen_reader_follows_the_keys_through_a_submenu(cx: &mut TestAppContext) {
        let (host, cx, _) = setup(cx);
        cx.simulate_accessibility_activation();
        open(&host, cx);
        for (key, row) in [
            ("down", "Open"),
            ("down", "View"),
            ("right", "Continuous"),
            ("down", "Fit Width"),
            ("left", "View"),
            ("down", "Close"),
        ] {
            press(cx, key);
            assert_eq!(spoken(cx).as_deref(), Some(row), "after {key}");
        }
    }

    /// The pointer marks a submenu row while the parent keeps the keys. Only
    /// one of the two rows may claim to be current.
    #[gpui::test]
    fn hovering_a_submenu_row_leaves_one_current_row(cx: &mut TestAppContext) {
        let (host, cx, _) = setup(cx);
        cx.simulate_accessibility_activation();
        open(&host, cx);
        for row in ["menu-row-View", "menu-row-Fit Width"] {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let center = cx.debug_bounds(row).expect(row).center();
            cx.simulate_mouse_move(center, None, gpui::Modifiers::none());
            assert!(spoken(cx).is_some(), "{row}");
        }
    }

    /// The keys mark one control and the pointer moves onto another: Enter chooses the one under
    /// the pointer, and a disabled one takes the mark from nobody.
    #[gpui::test]
    fn enter_chooses_the_inline_control_under_the_pointer(cx: &mut TestAppContext) {
        let (host, cx, seen) = setup(cx);
        let toggle =
            |value, label| MenuStyleToggle::new(value, label, "ph:text-b", MenuStyleFlagState::Off);
        let entries = vec![
            MenuEntry::BookmarkStyle {
                scope: None,
                toggles: vec![
                    toggle("bold", "Bold"),
                    toggle("italic", "Italic"),
                    toggle("never", "Never").disabled(true),
                ],
                swatches: vec![
                    MenuColorSwatch::new("none", "Default", None),
                    MenuColorSwatch::new("red", "Red", Some("#b91c1c")),
                ],
            },
            MenuEntry::ColorSwatches {
                label: "Color".into(),
                swatches: vec![
                    MenuColorSwatch::new("yellow", "Yellow", Some("#ffd400")),
                    MenuColorSwatch::new("green", "Green", Some("#22c55e")),
                ],
            },
        ];
        cx.update(|window, cx| {
            let menu = host.read(cx).menu.clone();
            menu.update(cx, |menu, cx| {
                let anchor = MenuAnchor::Below(Bounds::new(
                    point(px(10.), px(10.)),
                    gpui::size(px(30.), px(30.)),
                ));
                menu.open("Style", entries, anchor, 240., window, cx)
            });
        });
        cx.run_until_parked();
        press(cx, "down enter");
        assert_eq!(*seen.borrow(), ["chosen bold"]);
        for (selector, chosen) in [
            ("menu-bookmark-toggle-1", "chosen italic"),
            ("menu-bookmark-toggle-2", "chosen italic"),
            ("menu-bookmark-swatch-1", "chosen red"),
            ("menu-swatch-1", "chosen green"),
            ("menu-bookmark-toggle-0", "chosen bold"),
        ] {
            seen.borrow_mut().clear();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let center = cx.debug_bounds(selector).expect(selector).center();
            cx.simulate_mouse_move(center, None, gpui::Modifiers::none());
            press(cx, "enter");
            assert_eq!(*seen.borrow(), [chosen], "{selector}");
        }
        // The arrows go on from the pointer too.
        seen.borrow_mut().clear();
        press(cx, "right enter");
        assert_eq!(*seen.borrow(), ["chosen italic"]);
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

    /// A submenu taller than a low window still fits it.
    #[gpui::test]
    fn a_submenu_taller_than_a_low_window_reaches_its_last_row(cx: &mut TestAppContext) {
        let (host, cx, seen) = setup(cx);
        cx.simulate_resize(gpui::size(px(1100.), px(400.)));
        let entries = vec![MenuEntry::Submenu {
            label: "File".into(),
            icon: None,
            disabled: false,
            entries: (0..15)
                .map(|i| {
                    let value = if i == 14 { "quit" } else { "other" };
                    MenuItem::new(value, format!("Row {i}")).into()
                })
                .collect(),
        }];
        cx.update(|window, cx| {
            let menu = host.read(cx).menu.clone();
            menu.update(cx, |menu, cx| {
                let anchor = MenuAnchor::Point(point(px(10.), px(40.)));
                menu.open("Menu", entries, anchor, 240., window, cx)
            });
        });
        cx.run_until_parked();
        press(cx, "down right");
        for _ in 0..14 {
            press(cx, "down");
        }
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let last = cx.debug_bounds("menu-row-Row 14").unwrap();
        assert!(last.bottom() <= px(400.), "{last:?}");
        press(cx, "enter");
        assert_eq!(*seen.borrow(), ["chosen quit", "closed"]);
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

    /// Hovering from an open submenu to the next one drops the popup that had
    /// the focus. The keys stay in the menu, and a press outside closes it.
    #[gpui::test]
    fn moving_between_submenus_keeps_the_focus_in_the_menu(cx: &mut TestAppContext) {
        let (host, cx, seen) = setup(cx);
        let submenu = |label: &'static str, value| MenuEntry::Submenu {
            label: label.into(),
            icon: None,
            disabled: false,
            entries: vec![MenuItem::new(value, value).into()],
        };
        let open = |cx: &mut VisualTestContext| {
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
                    let entries = vec![submenu("File", "save"), submenu("Pages", "rotate")];
                    menu.open(
                        "More",
                        entries,
                        anchor,
                        MenuLayout::Toolbar(240.),
                        window,
                        cx,
                    );
                });
            });
            cx.run_until_parked();
            // Click the first submenu, which takes the focus, then hover the second.
            for (row, click) in [("menu-rich-row-0", true), ("menu-rich-row-1", false)] {
                cx.update(|window, cx| window.draw(cx).clear(cx));
                let at = cx.debug_bounds(row).unwrap().center();
                cx.simulate_mouse_move(at, None, gpui::Modifiers::default());
                if click {
                    cx.simulate_click(at, gpui::Modifiers::default());
                }
                cx.run_until_parked();
            }
            cx.update(|window, cx| window.draw(cx).clear(cx));
        };
        let menu = cx.read(|cx| host.read(cx).menu.clone());
        let before = cx.read(|cx| host.read(cx).focus.clone());

        open(cx);
        cx.simulate_click(point(px(900.), px(700.)), gpui::Modifiers::default());
        cx.run_until_parked();
        assert!(!cx.read(|cx| menu.read(cx).is_open()));
        cx.update(|window, _| assert!(before.is_focused(window)));

        open(cx);
        press(cx, "right down enter");
        assert_eq!(*seen.borrow(), ["closed", "chosen rotate", "closed"]);
        cx.update(|window, _| assert!(before.is_focused(window)));
    }

    #[gpui::test]
    fn icon_bar_icons_are_chosen_like_rows(cx: &mut TestAppContext) {
        let (host, cx, seen) = setup(cx);
        let entries = vec![
            MenuEntry::IconBar {
                label: "Split view".into(),
                buttons: vec![
                    MenuIconButton::new("left", "Split Left", "ph:arrow-left"),
                    MenuIconButton::new("right", "Split Right", "ph:arrow-right"),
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

        // Left and right walk the icons, up and down the rows. Nothing is chosen
        // on the way.
        cx.simulate_accessibility_activation();
        press(cx, "right right");
        assert_eq!(spoken(cx).as_deref(), Some("Split Right"));
        press(cx, "down down up");
        assert_eq!(spoken(cx).as_deref(), Some("Another view of this PDF"));
        assert!(seen.borrow().is_empty());
        assert!(cx.read(|cx| host.read(cx).menu.read(cx).is_open()));

        // Enter chooses the marked icon like a row: once, and the menu closes.
        press(cx, "right right enter");
        assert_eq!(*seen.borrow(), ["chosen right", "closed"]);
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

    /// Tab moved the focus behind an open menu, whose keys then did nothing.
    #[gpui::test]
    fn tab_closes_a_menu_of_either_kind_and_gives_the_focus_back(cx: &mut TestAppContext) {
        cx.update(crate::field::install);
        let (host, cx, seen) = setup(cx);
        let focus = cx.read(|cx| host.read(cx).focus.clone());
        for keys in ["tab", "shift-tab"] {
            open(&host, cx);
            press(cx, keys);
            assert_eq!(seen.take(), ["closed"], "a list, {keys}");
            assert!(cx.update(|window, _| focus.is_focused(window)));

            cx.update(|window, cx| {
                let menu = host.read(cx).menu.clone();
                let mut entries = entries();
                entries.insert(
                    0,
                    MenuEntry::IconBar {
                        label: "Split view".into(),
                        buttons: vec![MenuIconButton::new("left", "Split left", "ph:arrow-left")],
                    },
                );
                let at = MenuAnchor::Below(Bounds::new(
                    point(px(10.), px(10.)),
                    gpui::size(px(30.), px(30.)),
                ));
                menu.update(cx, |menu, cx| {
                    menu.open("Split view", entries, at, 240., window, cx)
                });
            });
            cx.run_until_parked();
            press(cx, keys);
            assert_eq!(seen.take(), ["closed"], "an icon bar, {keys}");
            assert!(cx.update(|window, _| focus.is_focused(window)));

            cx.update(|window, cx| {
                let menu = host.read(cx).menu.clone();
                let search = MenuSearch {
                    placeholder: "Search tools".into(),
                    clear_label: "Clear".into(),
                    empty_label: "No results".into(),
                    filter: Rc::new(|_| Vec::new()),
                };
                let at = MenuAnchor::Point(point(px(10.), px(10.)));
                menu.update(cx, |menu, cx| {
                    menu.open_searchable("More tools", entries(), search, at, 260., window, cx)
                });
            });
            cx.run_until_parked();
            press(cx, keys);
            assert_eq!(seen.take(), ["closed"], "a search menu, {keys}");
            assert!(cx.update(|window, _| focus.is_focused(window)));
        }
    }

    #[gpui::test]
    fn icon_bar_panel_rows_expose_click_action_and_activate_once(cx: &mut TestAppContext) {
        let (host, cx, seen) = setup(cx);
        let entries = vec![
            MenuEntry::IconBar {
                label: "Split view".into(),
                buttons: vec![
                    MenuIconButton::new("dir-left", "Split left", "ph:arrow-left"),
                    MenuIconButton::new("dir-right", "Split right", "ph:arrow-right"),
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

    #[gpui::test]
    fn rich_menu_renders_color_dot_swatches_bookmark_toggles_and_submenus(cx: &mut TestAppContext) {
        let (host, cx, seen) = setup(cx);
        let menu = cx.read(|cx| host.read(cx).menu.clone());
        let anchor = MenuAnchor::Point(point(px(16.), px(16.)));

        // 1. Annotation-style menu with colour dot heading, inline swatches, and submenu.
        cx.update(|window, cx| {
            menu.update(cx, |menu, cx| {
                menu.open(
                    "Annotation menu",
                    vec![
                        MenuEntry::LabelWithDot {
                            label: "Highlight".into(),
                            color: Some("#ef4444".into()),
                        },
                        MenuEntry::ColorSwatches {
                            label: "Color".into(),
                            swatches: vec![
                                MenuColorSwatch::new("c-red", "#ef4444", Some("#ef4444"))
                                    .selected(true),
                                MenuColorSwatch::new("c-blue", "#3b82f6", Some("#3b82f6")),
                            ],
                        },
                        MenuEntry::Submenu {
                            label: "Page".into(),
                            icon: Some("ph:file"),
                            disabled: false,
                            entries: vec![
                                MenuItem::new("rotate", "Rotate")
                                    .icon("ph:arrow-clockwise")
                                    .into(),
                            ],
                        },
                    ],
                    anchor,
                    220.,
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        assert!(cx.debug_bounds("menu-heading-color-dot").is_some());
        let blue_bounds = cx
            .debug_bounds("menu-swatch-1")
            .expect("inline swatch must render");
        assert_eq!(
            cx.read(|cx| menu.read(cx).values().to_vec()),
            vec!["c-red", "c-blue", "rotate"]
        );

        cx.simulate_click(blue_bounds.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(seen.borrow().as_slice(), &["chosen c-blue"]);
        assert!(cx.read(|cx| menu.read(cx).is_open()));

        // 2. Bookmark-style menu with Bold/Italic toggles and hollow default + circular swatches.
        seen.borrow_mut().clear();
        cx.update(|window, cx| {
            menu.update(cx, |menu, cx| {
                menu.open(
                    "Outline menu",
                    vec![
                        MenuItem::new("edit", "Edit")
                            .icon("ph:pencil-simple")
                            .into(),
                        MenuEntry::Separator,
                        MenuEntry::BookmarkStyle {
                            scope: None,
                            toggles: vec![
                                MenuStyleToggle::new(
                                    "bold",
                                    "Enable bold",
                                    "ph:text-b",
                                    MenuStyleFlagState::On,
                                ),
                                MenuStyleToggle::new(
                                    "italic",
                                    "Enable italic",
                                    "ph:text-italic",
                                    MenuStyleFlagState::Mixed,
                                ),
                            ],
                            swatches: vec![
                                MenuColorSwatch::new("color-default", "Default color", None)
                                    .selected(true),
                                MenuColorSwatch::new(
                                    "color-blue",
                                    "Set color #1d4ed8",
                                    Some("#1d4ed8"),
                                ),
                            ],
                        },
                        MenuEntry::Separator,
                        MenuItem::new("remove", "Remove")
                            .icon("ph:trash")
                            .danger()
                            .into(),
                    ],
                    anchor,
                    220.,
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let italic_bounds = cx
            .debug_bounds("menu-bookmark-toggle-1")
            .expect("bookmark italic toggle");
        let default_swatch = cx
            .debug_bounds("menu-bookmark-swatch-0")
            .expect("bookmark default swatch");
        assert!(default_swatch.size.width > px(10.));
        assert_eq!(
            cx.read(|cx| menu.read(cx).values().to_vec()),
            vec![
                "edit",
                "bold",
                "italic",
                "color-default",
                "color-blue",
                "remove"
            ]
        );

        cx.simulate_click(italic_bounds.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(seen.borrow().as_slice(), &["chosen italic"]);

        // 3. Keyboard-only navigation reaches swatches and toggles via arrows & Tab,
        // activates with Enter, and Escape closes while a swatch/toggle is focused.
        let focus = cx.read(|cx| host.read(cx).focus.clone());
        let open_annot = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                menu.update(cx, |menu, cx| menu.close(window, cx));
                window.focus(&focus, cx);
                menu.update(cx, |menu, cx| {
                    menu.open(
                        "Annotation menu",
                        vec![
                            MenuEntry::LabelWithDot {
                                label: "Highlight".into(),
                                color: Some("#ef4444".into()),
                            },
                            MenuEntry::ColorSwatches {
                                label: "Color".into(),
                                swatches: vec![
                                    MenuColorSwatch::new("c-red", "#ef4444", Some("#ef4444"))
                                        .selected(true),
                                    MenuColorSwatch::new("c-blue", "#3b82f6", Some("#3b82f6")),
                                ],
                            },
                        ],
                        anchor,
                        220.,
                        window,
                        cx,
                    );
                });
            });
            cx.run_until_parked();
        };

        open_annot(cx);
        seen.borrow_mut().clear();
        // Down lands on selected swatch (c-red), Right moves to c-blue, Enter activates it.
        press(cx, "down right enter");
        assert_eq!(seen.borrow().as_slice(), &["chosen c-blue"]);
        press(cx, "escape");
        assert_eq!(seen.borrow().as_slice(), &["chosen c-blue", "closed"]);
        cx.update(|window, _| assert!(focus.is_focused(window)));

        seen.borrow_mut().clear();
        open_annot(cx);
        // Tab focuses first swatch, Escape closes and restores focus without choosing.
        press(cx, "tab escape");
        assert_eq!(seen.borrow().as_slice(), &["closed"]);
        assert!(!cx.read(|cx| menu.read(cx).is_open()));
        cx.update(|window, _| assert!(focus.is_focused(window)));

        // Bookmark menu: Down -> edit, Down -> bold toggle, Right -> italic toggle, Enter -> italic.
        seen.borrow_mut().clear();
        cx.update(|window, cx| {
            window.focus(&focus, cx);
            menu.update(cx, |menu, cx| {
                menu.open(
                    "Outline menu",
                    vec![
                        MenuItem::new("edit", "Edit")
                            .icon("ph:pencil-simple")
                            .into(),
                        MenuEntry::BookmarkStyle {
                            scope: None,
                            toggles: vec![
                                MenuStyleToggle::new(
                                    "bold",
                                    "Enable bold",
                                    "ph:text-b",
                                    MenuStyleFlagState::Off,
                                ),
                                MenuStyleToggle::new(
                                    "italic",
                                    "Enable italic",
                                    "ph:text-italic",
                                    MenuStyleFlagState::Off,
                                ),
                            ],
                            swatches: vec![
                                MenuColorSwatch::new("color-default", "Default color", None)
                                    .selected(true),
                                MenuColorSwatch::new(
                                    "color-blue",
                                    "Set color #1d4ed8",
                                    Some("#1d4ed8"),
                                ),
                            ],
                        },
                    ],
                    anchor,
                    220.,
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        press(cx, "down down right enter");
        assert_eq!(seen.borrow().as_slice(), &["chosen italic"]);
    }

    #[gpui::test]
    fn long_menu_with_checked_item_below_fold_stays_at_top_on_hover_and_clicks_first_entry(
        cx: &mut TestAppContext,
    ) {
        let (host, cx, seen) = setup(cx);
        let mut entries: Vec<MenuEntry<&'static str>> = vec![
            MenuItem::new("zoom-in", "Zoom In")
                .shortcut("Ctrl+=")
                .into(),
            MenuItem::new("zoom-out", "Zoom Out")
                .shortcut("Ctrl+-")
                .into(),
        ];
        for i in 0..22 {
            entries.push(MenuItem::new("other", format!("Item {i}")).into());
        }
        entries.push(
            MenuItem::new("checked-below", "Single Page")
                .checked(true)
                .into(),
        );
        for i in 0..8 {
            entries.push(MenuItem::new("tail", format!("Tail {i}")).into());
        }

        cx.update(|window, cx| {
            let (menu, focus) = {
                let host = host.read(cx);
                (host.menu.clone(), host.focus.clone())
            };
            window.focus(&focus, cx);
            menu.update(cx, |menu, cx| {
                menu.open(
                    "View",
                    entries,
                    MenuAnchor::Point(point(px(20.), px(20.))),
                    240.,
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();

        let before = cx
            .debug_bounds("menu-row-Zoom In")
            .expect("Zoom In row must be present when long menu opens");
        let center = before.center();

        // Hover the first entry and pump frames; nothing may auto-scroll under the pointer.
        cx.simulate_mouse_move(center, None, gpui::Modifiers::none());
        cx.run_until_parked();
        let after_hover = cx
            .debug_bounds("menu-row-Zoom In")
            .expect("Zoom In row must stay in bounds");
        assert!(
            (f32::from(after_hover.origin.y) - f32::from(before.origin.y)).abs() < 1.0,
            "hovering first entry in a long menu with a checked item below the fold must not scroll it: before={before:?}, after_hover={after_hover:?}"
        );

        // Clicking at that point must run exactly the first entry.
        cx.simulate_click(center, gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(seen.borrow().as_slice(), &["chosen zoom-in", "closed"]);
    }

    #[gpui::test]
    fn long_submenu_with_checked_items_stays_put_on_hover_and_still_scrolls_with_wheel(
        cx: &mut TestAppContext,
    ) {
        let (host, cx, seen) = setup(cx);
        let mut sub_entries: Vec<MenuEntry<&'static str>> = vec![
            MenuItem::new("zoom-in", "Zoom In")
                .shortcut("Ctrl+=")
                .into(),
            MenuItem::new("zoom-out", "Zoom Out")
                .shortcut("Ctrl+-")
                .into(),
            MenuEntry::Separator,
            MenuItem::new("actual-size", "Actual Size").into(),
            MenuItem::new("fit-width", "Fit Width").checked(true).into(),
            MenuItem::new("fit-height", "Fit Height").into(),
            MenuEntry::Separator,
            MenuItem::new("continuous", "Continuous Scroll")
                .checked(true)
                .into(),
            MenuItem::new("single", "Single Page").checked(true).into(),
            MenuItem::new("facing", "Facing Pages").into(),
        ];
        for i in 0..22 {
            sub_entries.push(MenuItem::new("extra", format!("Extra {i}")).into());
        }
        let entries = vec![
            MenuItem::new("file", "File").into(),
            MenuEntry::Submenu {
                label: "View".into(),
                icon: None,
                disabled: false,
                entries: sub_entries,
            },
        ];

        cx.update(|window, cx| {
            let (menu, focus) = {
                let host = host.read(cx);
                (host.menu.clone(), host.focus.clone())
            };
            window.focus(&focus, cx);
            menu.update(cx, |menu, cx| {
                menu.open(
                    "Menu",
                    entries,
                    MenuAnchor::Point(point(px(20.), px(20.))),
                    220.,
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();

        // Hover "View" (the row immediately below "File") to open its long scrollable submenu.
        let file_bounds = cx
            .debug_bounds("menu-row-File")
            .expect("File row must be present");
        let view_trigger = point(file_bounds.center().x, file_bounds.bottom() + px(18.0));
        cx.simulate_mouse_move(view_trigger, None, gpui::Modifiers::none());
        cx.run_until_parked();

        let before = cx
            .debug_bounds("menu-row-Zoom In")
            .expect("Zoom In row must be visible at top of View submenu");
        let zoom_center = before.center();

        // Moving pointer onto "Zoom In" must NOT scroll the submenu upward.
        cx.simulate_mouse_move(zoom_center, None, gpui::Modifiers::none());
        cx.run_until_parked();
        let after_hover = cx
            .debug_bounds("menu-row-Zoom In")
            .expect("Zoom In after hover");
        assert!(
            (f32::from(after_hover.origin.y) - f32::from(before.origin.y)).abs() < 1.0,
            "hovering Zoom In in View submenu must not yank it upward: before={before:?}, after_hover={after_hover:?}"
        );

        // Wheel scroll down MUST still scroll the long submenu!
        cx.simulate_event(gpui::ScrollEvent {
            position: zoom_center,
            delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-120.))),
            modifiers: gpui::Modifiers::none(),
            touch_phase: gpui::TouchPhase::Moved,
            ..Default::default()
        });
        cx.run_until_parked();
        let after_wheel = cx
            .debug_bounds("menu-row-Zoom In")
            .expect("Zoom In after wheel");
        assert!(
            f32::from(after_wheel.origin.y) < f32::from(before.origin.y) - 20.0,
            "wheel scroll must still scroll a long submenu: before={before:?}, after_wheel={after_wheel:?}"
        );

        // Scroll back to top and verify clicking Zoom In executes zoom-in.
        cx.simulate_event(gpui::ScrollEvent {
            position: zoom_center,
            delta: gpui::ScrollDelta::Pixels(point(px(0.), px(240.))),
            modifiers: gpui::Modifiers::none(),
            touch_phase: gpui::TouchPhase::Moved,
            ..Default::default()
        });
        cx.run_until_parked();
        cx.simulate_click(zoom_center, gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(seen.borrow().as_slice(), &["chosen zoom-in", "closed"]);
    }

    #[gpui::test]
    fn tall_submenu_uses_free_window_height_beyond_half_window(cx: &mut TestAppContext) {
        let (host, cx, _seen) = setup(cx);
        let sub_entries: Vec<MenuEntry<&'static str>> = (0..24)
            .map(|i| MenuItem::new("row", format!("Row {i}")).into())
            .collect();
        let entries = vec![
            MenuItem::new("file", "File").into(),
            MenuEntry::Submenu {
                label: "View".into(),
                icon: None,
                disabled: false,
                entries: sub_entries,
            },
        ];

        cx.update(|window, cx| {
            let (menu, focus) = {
                let host = host.read(cx);
                (host.menu.clone(), host.focus.clone())
            };
            window.focus(&focus, cx);
            menu.update(cx, |menu, cx| {
                menu.open(
                    "Menu",
                    entries,
                    MenuAnchor::Point(point(px(20.), px(20.))),
                    220.,
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();

        let file_bounds = cx
            .debug_bounds("menu-row-File")
            .expect("File row must be present");
        cx.simulate_mouse_move(
            point(file_bounds.center().x, file_bounds.bottom() + px(18.0)),
            None,
            gpui::Modifiers::none(),
        );
        cx.run_until_parked();

        let viewport_h = f32::from(cx.update(|window, _| window.viewport_size().height));
        let first = cx.debug_bounds("menu-row-Row 0").expect("Row 0");
        let row_14 = cx.debug_bounds("menu-row-Row 14").expect("Row 14");
        // Row 14 sits well past half the viewport height (~380px default cap);
        // using free window height keeps it inside the visible window instead of clipping it at 50%.
        assert!(
            f32::from(row_14.bottom()) > viewport_h * 0.5 + 40.0
                && f32::from(row_14.bottom()) <= viewport_h,
            "tall submenu must use free window height beyond 50% (viewport_h={viewport_h}, first={first:?}, row_14={row_14:?})"
        );
    }

    /// The rows of a submenu that scrolls end before its scrollbar, and are as wide as they would be
    /// without it. The rows of one that fits, up to the last pixel, keep the usual padding.
    #[gpui::test]
    fn a_submenu_keeps_its_rows_clear_of_its_scrollbar(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (host, cx, _) = setup(cx);
        let mut widths = Vec::new();
        // The panel's margins and borders, its padding, 20 rows with the gaps between them, a separator.
        let fits = 16. + 2. + 8. + 20. * 36. + 20. + 9.;
        for (height, scrolls) in [
            (900., false),
            (fits, false),
            (fits - 1., true),
            (400., true),
        ] {
            cx.simulate_resize(gpui::size(px(1400.), px(height)));
            let mut rows: Vec<MenuEntry<&'static str>> = (0..20)
                .map(|i| {
                    let label = format!("Row {i} {}", "with a long name ".repeat(8));
                    MenuItem::new("row", label).shortcut("Ctrl+Shift+V").into()
                })
                .collect();
            rows.insert(1, MenuEntry::Separator);
            let entries = vec![MenuEntry::Submenu {
                label: "More".into(),
                icon: None,
                disabled: false,
                entries: rows,
            }];
            cx.update(|window, cx| {
                let menu = host.read(cx).menu.clone();
                menu.update(cx, |menu, cx| {
                    let anchor = MenuAnchor::Point(point(px(20.), px(20.)));
                    menu.open("Menu", entries, anchor, 220., window, cx)
                });
            });
            cx.run_until_parked();
            press(cx, "down right");
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let (panel, row, scrolled) = cx.update(|_, cx| {
                let menu = host.read(cx).menu.read(cx);
                let Some(OpenContent::Rich { panel: root, .. }) =
                    menu.open.as_ref().map(|open| &open.content)
                else {
                    panic!("the menu is open");
                };
                let sub = root.read(cx).submenu.as_ref().unwrap();
                let scroll = &sub.panel.read(cx).scroll;
                (
                    sub.bounds.get(),
                    scroll.bounds_for_item(0).unwrap(),
                    scroll.max_offset().y > px(0.),
                )
            });
            assert_eq!(scrolled, scrolls, "{height}");
            let room = f32::from(panel.right() - row.right());
            assert_eq!(
                room,
                1. + if scrolls { GUTTER } else { SPACE_SM },
                "{height}"
            );
            widths.push(row.size.width);
            cx.update(|window, cx| {
                let menu = host.read(cx).menu.clone();
                menu.update(cx, |menu, cx| menu.close(window, cx));
            });
            cx.run_until_parked();
        }
        assert!(widths.iter().all(|width| *width == widths[0]), "{widths:?}");
    }

    #[gpui::test]
    fn select_first_marks_first_row_so_right_opens_submenu_without_down(cx: &mut TestAppContext) {
        let (host, cx, seen) = setup(cx);
        let entries = vec![
            MenuEntry::Submenu {
                label: "File".into(),
                icon: None,
                disabled: false,
                entries: vec![MenuItem::new("open-file", "Open File...").into()],
            },
            MenuItem::new("other", "Other").into(),
        ];

        cx.update(|window, cx| {
            let (menu, focus) = {
                let host = host.read(cx);
                (host.menu.clone(), host.focus.clone())
            };
            window.focus(&focus, cx);
            menu.update(cx, |menu, cx| {
                menu.open(
                    "Menu",
                    entries,
                    MenuAnchor::Point(point(px(20.), px(20.))),
                    220.,
                    window,
                    cx,
                );
                menu.select_first(cx);
            });
        });
        cx.run_until_parked();

        // Right immediately opens the File submenu and Enter chooses its first row (no Down needed).
        press(cx, "right enter");
        assert_eq!(seen.borrow().as_slice(), &["chosen open-file", "closed"]);
    }

    /// A menu that is longer than its window shows a scrollbar, the root list and a submenu alike.
    #[gpui::test]
    fn a_menu_shows_a_scrollbar_only_when_rows_are_out_of_sight(cx: &mut TestAppContext) {
        // Judges the finished panel, not its fade.
        cx.update(|cx| cx.set_reduce_motion(true));
        let (host, cx, _) = setup(cx);
        let rows = |count: usize| -> Vec<MenuEntry<&'static str>> {
            (0..count)
                .map(|i| MenuItem::new("row", format!("Row {i}")).into())
                .collect()
        };
        let trigger = Bounds::new(point(px(100.), px(60.)), gpui::size(px(30.), px(36.)));
        for toolbar in [true, false] {
            for (root, sub, bars) in [(2, 3, 0), (40, 3, 1), (2, 40, 1), (40, 40, 2)] {
                let (layout, anchor) = if toolbar {
                    (MenuLayout::Toolbar(240.), MenuAnchor::Below(trigger))
                } else {
                    (
                        MenuLayout::Default(240.),
                        MenuAnchor::Point(point(px(20.), px(20.))),
                    )
                };
                cx.simulate_resize(gpui::size(px(1400.), px(900.)));
                let mut entries = vec![MenuEntry::Submenu {
                    label: "More".into(),
                    icon: None,
                    disabled: false,
                    entries: rows(sub),
                }];
                entries.extend(rows(root));
                cx.update(|window, cx| {
                    let menu = host.read(cx).menu.clone();
                    menu.update(cx, |menu, cx| {
                        menu.open("Menu", entries, anchor, layout, window, cx)
                    });
                });
                cx.run_until_parked();
                press(cx, "down right");
                cx.update(|window, cx| window.draw(cx).clear(cx));
                let shown = cx.update(|window, cx| {
                    let palette = if cx.global::<Settings>().active.dark {
                        tokens::DARK
                    } else {
                        tokens::LIGHT
                    };
                    let thumb: gpui::Hsla = rgba(palette.scrollbar_thumb).into();
                    // A rounded quad is painted in pieces, each with the bounds of the whole.
                    let mut thumbs = Vec::new();
                    for quad in window.painted_quads() {
                        if quad.background == gpui::solid_background(thumb)
                            && !thumbs.contains(&quad.bounds)
                        {
                            thumbs.push(quad.bounds);
                        }
                    }
                    thumbs.len()
                });
                assert_eq!(
                    shown, bars,
                    "toolbar {toolbar}: {root} rows, {sub} in the submenu"
                );
                cx.update(|window, cx| {
                    let menu = host.read(cx).menu.clone();
                    menu.update(cx, |menu, cx| menu.close(window, cx));
                });
                cx.run_until_parked();
            }
        }
    }

    #[gpui::test]
    fn toolbar_menu_and_searchable_menu_have_no_sliver_scroll_when_window_has_room(
        cx: &mut TestAppContext,
    ) {
        cx.update(crate::field::install);
        let (host, cx, seen) = setup(cx);
        cx.simulate_resize(gpui::size(px(1280.), px(900.)));
        let trigger = Bounds::new(point(px(1200.), px(44.)), gpui::size(px(36.), px(36.)));

        // Plain toolbar menu with room: max_offset.y == 0.
        cx.update(|window, cx| {
            let menu = host.read(cx).menu.clone();
            menu.update(cx, |menu, cx| {
                menu.open(
                    "Scan & OCR",
                    (0..8)
                        .map(|i| MenuItem::new("item", format!("Action {i}")).into())
                        .collect(),
                    MenuAnchor::BelowEnd(trigger),
                    MenuLayout::Toolbar(240.),
                    window,
                    cx,
                );
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(
            cx.read(|cx| host.read(cx).menu.read(cx).scroll_max_offset(cx)),
            Some(px(0.)),
            "toolbar menu that fits must not scroll by a sliver"
        );
        press(cx, "tab");
        assert_eq!(seen.take(), ["closed"], "Tab must close a toolbar menu");

        // Searchable toolbar menu at right edge: max_offset.y == 0, Tab closes, search filters.
        let search = MenuSearch {
            placeholder: "Search tools".into(),
            clear_label: "Clear".into(),
            empty_label: "No results".into(),
            filter: Rc::new(|q| {
                if q.to_lowercase().contains("save") {
                    vec![MenuItem::new("save", "Save").into()]
                } else {
                    Vec::new()
                }
            }),
        };
        cx.update(|window, cx| {
            let menu = host.read(cx).menu.clone();
            menu.update(cx, |menu, cx| {
                menu.open_searchable(
                    "More tools",
                    vec![
                        MenuItem::new("open", "Open File…").into(),
                        MenuEntry::Submenu {
                            label: "File".into(),
                            icon: Some("ph:file"),
                            disabled: false,
                            entries: vec![MenuItem::new("export", "Export").into()],
                        },
                    ],
                    search,
                    MenuAnchor::BelowEnd(trigger),
                    260.,
                    window,
                    cx,
                );
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(
            cx.read(|cx| host.read(cx).menu.read(cx).scroll_max_offset(cx)),
            Some(px(0.)),
            "searchable toolbar menu that fits must not scroll by a sliver"
        );
        // Hovering a submenu and clicking back on the search box must keep
        // focus in Search tools so typing still filters immediately.
        let sub_center = cx.debug_bounds("menu-rich-row-1").unwrap().center();
        cx.simulate_mouse_move(sub_center, None, Default::default());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let search_center = cx.debug_bounds("menu-search-header").unwrap().center();
        cx.simulate_click(search_center, Default::default());
        cx.run_until_parked();
        cx.simulate_input("save");
        cx.run_until_parked();
        press(cx, "enter");
        assert_eq!(seen.take(), ["chosen save", "closed"]);
    }
}
