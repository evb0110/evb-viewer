//! The component layer (D32): Stable's design tokens, the theme built on
//! them and the only code that calls `gpui-component`. Feature code reads
//! colours through `shell::theme::Theme` and never names the library.
#[cfg(all(test, target_os = "linux"))]
mod atspi_tests;
pub mod checkbox;
pub mod choice;
pub mod chrome;
pub mod color_picker;
pub mod contrast;
pub mod dialog;
pub mod disclosure;
pub mod handle;
pub mod icon_button;
pub mod kept;
pub mod markdown;
pub mod menu;
pub mod motion;
pub mod number_field;
pub mod popover;
pub mod progress_bar;
pub mod sash;
pub mod search_field;
pub mod segmented;
pub mod select;
pub mod slider;
pub(crate) mod swatch;
pub mod switch;
pub mod toast;
pub mod tokens;
pub mod tooltip;

#[allow(unused_imports)]
pub use checkbox::{Checkbox, CheckboxColor, CheckboxSize, CheckboxState, CheckboxVariant};
#[allow(unused_imports)]
pub use choice::{
    Badge, BadgeSize, BadgeTone, BadgeVariant, ChoiceRow, RadioCard, RadioCardGroup,
    RadioCardVariant, RadioGroup, RadioIndicator, RadioOrientation,
};
pub use color_picker::{
    ColorCancelled, ColorChanged, ColorCommitted, ColorPicker, ColorPickerLabels, color_picker,
};
pub use dialog::{Dialog, DialogButton};
#[allow(unused_imports)]
pub use disclosure::{CaretSide, Disclosure};
pub use gpui_component::{
    Sizable, Size as ButtonSize,
    button::{Button, ButtonVariants},
};
#[allow(unused_imports)]
pub use icon_button::IconButton;
#[allow(unused_imports)]
pub use kept::Kept;
pub use markdown::{CodeCopyHandler, MarkdownLabels, markdown};
pub use menu::{
    Menu, MenuAnchor, MenuChosen, MenuColorSwatch, MenuEntry, MenuIconButton, MenuItem, MenuSearch,
    MenuStyleFlagState, MenuStyleToggle, menu_layer,
};
#[allow(unused_imports)]
pub use number_field::{
    NumberChanged, NumberCommitted, NumberDensity, NumberField, NumberFieldConfig,
    NumberFieldElement, format_localized_number, number_field, parse_localized_number,
};
#[allow(unused_imports)]
pub use popover::{Popover, PopoverAlign, PopoverClosed, PopoverElement, PopoverSide, popover};
#[allow(unused_imports)]
pub use progress_bar::{ProgressBar, ProgressBarVariant};
pub use sash::{Sash, SashAdjacent, SashChange, SashPanel};
#[allow(unused_imports)]
pub use search_field::{
    FieldFrame, SearchChanged, SearchCleared, SearchField, focus_on_press, search_field, text_field,
};
#[allow(unused_imports)]
pub use segmented::{SegmentOption, SegmentedControl, SegmentedVariant};
#[allow(unused_imports)]
pub use select::{Select, SelectChanged, SelectElement, SelectIcon, SelectOption, select};
pub use slider::{Slider, SliderChanged, SliderRange, SliderReleased, slider};
#[allow(unused_imports)]
pub use switch::{Switch, SwitchSize};
pub use toast::{
    ToastAction, ToastCarryover, ToastHost, ToastItem, ToastLabels, ToastLifetime, ToastTone,
    toast_layer,
};
#[allow(unused_imports)]
pub use tooltip::{
    TOOLTIP_DELAY, TooltipExt, arm_tooltips, dismiss_active_tooltips, is_dismissed,
    note_tooltip_overlay,
};

/// An element that is a heading of a level from 1 to 6. A dialog, panel or page section is 2.
pub trait Heading: StatefulInteractiveElement {
    fn heading(self, level: usize) -> Self {
        // AccessKit counts levels from zero.
        self.role(Role::Heading).aria_level(level - 1)
    }
}
impl<T: StatefulInteractiveElement> Heading for T {}

use crate::shell::{catalog::LANGUAGES, settings::Settings, theme::Theme as Colors};
use gpui::{
    AnyView, App, Context, Entity, KeyBinding, Role, StatefulInteractiveElement, Window, px,
};
use gpui_component::theme::{Theme, ThemeMode};
use std::borrow::Cow;

/// Give the inner scrollport first claim on wheel input. At an edge, the enclosing
/// scroll area can take the next wheel packet instead of stretching the list.
pub(crate) fn nested_vertical_wheel(
    id: impl Into<gpui::ElementId>,
    handle: &gpui::ScrollHandle,
    child: impl gpui::IntoElement,
) -> impl gpui::IntoElement {
    gpui_base::ScrollBounce::new(id, handle, child).enabled(false)
}

/// Give a control the hand cursor when it navigates to a destination.
pub(crate) fn navigation_cursor<E: gpui::Styled>(element: E) -> E {
    element.cursor_pointer()
}

/// Outward clearance needed inside a clipping or scrolling container so a focused
/// child's `FOCUS_RING_WIDTH` box-shadow ring is never cut off on any edge.
pub fn focus_ring_bleed(scale: f32) -> gpui::Pixels {
    px((tokens::FOCUS_RING_WIDTH * scale.max(1.0)).ceil() + 1.0)
}

/// Vertical scroll container that preserves focus-ring clearance on its left, right,
/// and bottom edges by bleeding outward into its parent's padding by
/// [`focus_ring_bleed`] and padding back inward by the same amount, keeping child
/// controls aligned with siblings outside the scroll region.
pub fn focus_ring_scroll_y(
    id: impl Into<gpui::ElementId>,
    scale: f32,
) -> gpui::Stateful<gpui::Div> {
    use gpui::{InteractiveElement as _, StatefulInteractiveElement as _, Styled as _};
    let bleed = focus_ring_bleed(scale);
    gpui::div()
        .id(id)
        .flex()
        .flex_col()
        .min_w_0()
        .min_h_0()
        .mx(-bleed)
        .px(bleed)
        .pb(bleed)
        .overflow_hidden()
        .overflow_y_scroll()
}

/// The library's window root. Its overlays (dialogs, popovers, toasts) need
/// it as each window's root view.
pub type Root = gpui_component::Root;

/// The window as the app sees it: Stable's `100vw` by `100vh`. A
/// client-decorated Linux window is larger than this by the shadow margin and
/// the 1 px border the root draws on every side that is not tiled, and
/// `viewport_size` includes both.
pub fn content_size(window: &Window) -> gpui::Size<gpui::Pixels> {
    let margin = gpui_component::window_paddings(window);
    let viewport = window.viewport_size();
    let gpui::Decorations::Client { tiling } = window.window_decorations() else {
        return viewport;
    };
    let snap = |margin, tiled: bool| {
        let border = if tiled { px(0.) } else { px(1.) };
        window.pixel_snap(margin) + window.pixel_snap(border)
    };
    gpui::size(
        viewport.width - snap(margin.left, tiling.left) - snap(margin.right, tiling.right),
        viewport.height - snap(margin.top, tiling.top) - snap(margin.bottom, tiling.bottom),
    )
}

/// Stable's UI family (`--app-font-ui`), embedded as static faces made by
/// desktop/scripts/ui-font.py from Stable's own Noto Sans subsets.
pub const FONT: &str = tokens::FONT_UI[0];

/// Resolves the first installed serif family from Stable's `--app-font-display`
/// stack (`Georgia`, `Iowan Old Style`, `Noto Serif`, `Times New Roman`, `serif`),
/// so Linux hosts with `Noto Serif` render serif headings instead of falling
/// back to the UI sans-serif font.
pub fn display_font(cx: &App) -> &'static str {
    static DISPLAY: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    DISPLAY.get_or_init(|| {
        let installed = cx.text_system().all_font_names();
        for &candidate in tokens::FONT_DISPLAY {
            if installed
                .iter()
                .any(|name| name.eq_ignore_ascii_case(candidate))
            {
                return candidate;
            }
        }
        tokens::FONT_DISPLAY[0]
    })
}

/// Resolves the first installed monospace family from Stable's `--app-font-mono`
/// stack plus common Linux monospace faces, so Linux hosts never fall back to
/// the proportional UI font when CSS's generic `"ui-monospace"` name is absent.
pub fn mono_font(cx: &App) -> &'static str {
    static MONO: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    MONO.get_or_init(|| {
        let installed = cx.text_system().all_font_names();
        const LINUX_FALLBACKS: &[&str] = &[
            "DejaVu Sans Mono",
            "Noto Sans Mono",
            "Ubuntu Mono",
            "Droid Sans Mono",
            "JetBrains Mono",
            "Fira Code",
        ];
        for &candidate in tokens::FONT_MONO.iter().chain(LINUX_FALLBACKS.iter()) {
            if matches!(candidate, "ui-monospace" | "monospace") {
                continue;
            }
            if installed
                .iter()
                .any(|name| name.eq_ignore_ascii_case(candidate))
            {
                return candidate;
            }
        }
        "monospace"
    })
}

/// Attaches an always-visible vertical scrollbar to a `relative()` parent
/// whose child tracks `handle` (D32 wrapper around `gpui_component::scroll`).
pub fn vertical_scrollbar(parent: gpui::Div, handle: &gpui::ScrollHandle) -> gpui::Div {
    use gpui_component::scroll::ScrollableElement as _;
    parent.vertical_scrollbar(handle)
}

fn fonts() -> Vec<Cow<'static, [u8]>> {
    vec![
        Cow::Borrowed(include_bytes!("../../assets/fonts/EVBNotoSans-Regular.ttf")),
        Cow::Borrowed(include_bytes!("../../assets/fonts/EVBNotoSans-Medium.ttf")),
        Cow::Borrowed(include_bytes!(
            "../../assets/fonts/EVBNotoSans-SemiBold.ttf"
        )),
        Cow::Borrowed(include_bytes!("../../assets/fonts/EVBNotoSans-Bold.ttf")),
        Cow::Borrowed(include_bytes!("../../assets/fonts/EVBNotoSans-Italic.ttf")),
    ]
}

/// Next's Phosphor icons by their `ph:` names for `svg().path(..)`, in feature code and in the
/// library components the wrappers fill with Next's icons. Register it on
/// the application before it runs.
pub struct Assets;

impl gpui::AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        Ok(crate::shell::icons::svg(path).map(Cow::Borrowed))
    }

    fn list(&self, _path: &str) -> gpui::Result<Vec<gpui::SharedString>> {
        Ok(Vec::new())
    }
}

/// Install once, before any window opens and before the app binds its keys.
pub fn install(cx: &mut App) {
    if let Err(error) = cx.text_system().add_fonts(fonts()) {
        log::warn!("cannot load the UI font: {error:#}");
    }
    let before = cx.key_bindings().borrow().bindings().count();
    gpui_component::init(cx);
    // The library binds Tab, Copy and Shift+F10 for the whole window (its
    // `Root` context, or none) and its inspector in debug builds. Next's
    // workspace owns window-wide keys, so only bindings scoped to a library
    // component remain; they act only inside that component.
    let kept: Vec<KeyBinding> = cx
        .key_bindings()
        .borrow()
        .bindings()
        .enumerate()
        .filter(|(index, binding)| *index < before || !window_wide(binding))
        .map(|(_, binding)| binding.clone())
        .collect();
    cx.clear_key_bindings();
    cx.bind_keys(kept);
    gpui_component::set_icon_resolver(cx, |path, _| library_icon(path).map(Into::into));
    sync(cx);
    cx.observe_global::<Settings>(sync).detach();
}

/// The Phosphor icon drawn for a library component's own icon (D32: its Lucide set never
/// reaches users). Icons the wrapped components do not draw stay unmapped.
fn library_icon(path: &str) -> Option<&'static str> {
    Some(match path {
        "icons/chevron-right.svg" => "ph:caret-right",
        "icons/chevron-left.svg" => "ph:caret-left",
        "icons/check.svg" => "ph:check",
        "icons/close.svg" => "ph:x",
        "icons/info.svg" => "ph:info",
        "icons/triangle-alert.svg" => "ph:warning",
        "icons/circle-check.svg" => "ph:check-circle",
        "icons/circle-x.svg" => "ph:warning-circle",
        _ => return None,
    })
}

fn window_wide(binding: &KeyBinding) -> bool {
    binding
        .predicate()
        .is_none_or(|context| context.to_string() == "Root")
}

/// Wrap a window's content view in the library root.
pub fn root(view: impl Into<AnyView>, window: &mut Window, cx: &mut Context<Root>) -> Root {
    Root::new(view, window, cx)
}

/// The content view a window's root wraps, if it is a `V`.
pub fn content<V: 'static>(root: &Root) -> Option<Entity<V>> {
    root.view().clone().downcast::<V>().ok()
}

/// The library's mode, locale and colours follow Next's settings.
fn sync(cx: &mut App) {
    let Some(settings) = cx.try_global::<Settings>() else {
        return;
    };
    let dark = settings.active.dark;
    let locale = LANGUAGES[settings.active.strings.language].0;
    if *gpui_component::locale() != *locale {
        gpui_component::set_locale(locale);
    }
    let mode = if contrast::is_dark(dark) {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    if Theme::global(cx).mode != mode {
        Theme::change(mode, None, cx);
    }
    let colors = Colors::new(dark);
    let palette = crate::ui::contrast::palette(dark);
    let hsla = |value: u32| -> gpui::Hsla { gpui::rgba(value).into() };
    let mono = mono_font(cx);
    Theme::update(cx, |theme| {
        theme.background = colors.chrome;
        theme.foreground = colors.text;
        theme.border = colors.border;
        theme.input = colors.strong_border;
        theme.ring = colors.primary;
        theme.caret = colors.strong;
        theme.primary = colors.primary;
        theme.primary_hover = hsla(palette.primary_hover);
        theme.primary_active = hsla(palette.primary_hover);
        theme.primary_foreground = hsla(palette.primary_fg);
        theme.muted = hsla(palette.bg_muted);
        theme.muted_foreground = colors.muted;
        theme.accent = colors.hover;
        theme.accent_foreground = colors.text;
        theme.secondary = hsla(palette.bg_muted);
        theme.secondary_hover = colors.hover;
        theme.secondary_foreground = colors.text;
        theme.popover = colors.overlay;
        theme.popover_foreground = colors.text;
        theme.overlay = colors.scrim;
        theme.danger = colors.error;
        if contrast::active() {
            theme.danger_foreground = hsla(palette.text_inverted);
            theme.button_danger_foreground = hsla(palette.text_inverted);
        }
        theme.warning = hsla(palette.warning);
        theme.info = colors.info;
        theme.success = colors.success;
        theme.selection = colors.accent_soft;
        theme.switch = hsla(palette.bg_accented);
        theme.switch_thumb = colors.chrome;
        theme.list_hover = colors.hover;
        theme.list_active = colors.selected;
        theme.title_bar = colors.tab_bar;
        theme.tab_bar = colors.tab_bar;
        theme.sidebar = hsla(palette.sidebar_bg);
        theme.sidebar_border = hsla(palette.sidebar_border);
        theme.scrollbar_thumb = hsla(palette.scrollbar_thumb);
        theme.scrollbar_thumb_hover = hsla(palette.scrollbar_thumb_hover);
        // Keep scrollbars visible whenever a scrollable component (such as a tall
        // submenu) actually overflows so users have an immediate cue that more rows exist.
        theme.scrollbar_mode = gpui_component::scroll::ScrollbarMode::Always;
        theme.link = colors.primary;
        theme.window_border = colors.border;
        theme.font_family = FONT.into();
        theme.mono_font_family = mono.into();
        theme.radius = px(tokens::CONTROL_RADIUS);
        theme.radius_lg = px(tokens::RADIUS_3XL);
    });
}

/// The accessibility nodes of the drawn window: each has `aria.role`, `aria.label` and so on.
/// The test must call `simulate_accessibility_activation` before it draws.
#[cfg(test)]
pub(crate) fn a11y_nodes(window: &gpui::Window) -> serde_json::Map<String, serde_json::Value> {
    let tree = window
        .debug_a11y_tree_json()
        .expect("accessibility is active");
    let mut tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
    match tree["nodes"].take() {
        serde_json::Value::Object(nodes) => nodes,
        other => panic!("no nodes: {other}"),
    }
}

/// The drawn controls, headings and lists a screen reader cannot name, with where each was made.
#[cfg(test)]
pub(crate) fn a11y_unnamed(surface: &str, window: &gpui::Window) -> Vec<String> {
    const NAMED: &[&str] = &[
        "Button",
        "CheckBox",
        "ComboBox",
        "Dialog",
        "Heading",
        "Image",
        "Link",
        "List",
        "ListBox",
        "ListBoxOption",
        "ListItem",
        "Menu",
        "MenuItem",
        "MenuItemCheckBox",
        "MenuItemRadio",
        "ProgressIndicator",
        "RadioButton",
        "RadioGroup",
        "SearchInput",
        "Slider",
        "SpinButton",
        "Splitter",
        "Switch",
        "Tab",
        "TabList",
        "TextInput",
        "Toolbar",
        "Tree",
        "TreeItem",
    ];
    let nodes = a11y_nodes(window);
    let mut named = 0;
    let mut unnamed = Vec::new();
    for node in nodes.values() {
        let aria = &node["aria"];
        let role = aria["role"].as_str().unwrap_or_default();
        if !NAMED.contains(&role) {
            continue;
        }
        if role == "Heading" && aria["level"].is_null() {
            unnamed.push(format!(
                "{surface}: Heading without a level {} at {}",
                node["element_id"], node["source_location"]
            ));
        }
        if aria["label"]
            .as_str()
            .is_some_and(|label| !label.trim().is_empty())
        {
            named += 1;
        } else {
            unnamed.push(format!(
                "{surface}: {role} {} at {}",
                node["element_id"], node["source_location"]
            ));
        }
    }
    if named == 0 {
        unnamed.push(format!("{surface}: no named controls"));
    }
    unnamed
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Action, BorrowAppContext, KeyBinding, TestAppContext};

    gpui::actions!(next, [Probe]);

    fn bound(cx: &App, keys: &'static str, context: &str) -> Vec<String> {
        let keystrokes: Vec<_> = keys
            .split(' ')
            .map(|k| gpui::Keystroke::parse(k).unwrap())
            .collect();
        let context = [gpui::KeyContext::parse(context).unwrap()];
        cx.key_bindings()
            .borrow()
            .bindings_for_input(&keystrokes, &context)
            .0
            .iter()
            .map(|binding| binding.action().name().to_owned())
            .collect()
    }

    /// The library never takes a window-wide key from Next's dispatch; its
    /// component keys stay inside its components.
    #[gpui::test]
    fn library_keys_leave_next_window_keys_alone(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.bind_keys([KeyBinding::new("ctrl-b", Probe, None)]);
            install(cx);
            assert_eq!(bound(cx, "ctrl-b", "Workspace"), [Probe.name()]);
            for keys in [
                "tab",
                "shift-tab",
                "ctrl-c",
                "cmd-c",
                "shift-f10",
                "ctrl-shift-i",
                "cmd-alt-i",
            ] {
                assert_eq!(bound(cx, keys, "Root"), Vec::<String>::new(), "{keys}");
            }
            assert!(!bound(cx, "escape", "Dialog").is_empty());
        });
    }

    /// Every icon name in the source paints from the asset source, the
    /// sidebar's tab icons included (`svg().path(..)` had no source before).
    #[test]
    fn every_icon_named_in_the_source_has_an_asset() {
        use gpui::AssetSource;
        let mut names = std::collections::BTreeSet::new();
        let mut pending = vec![std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")];
        while let Some(dir) = pending.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    let source = std::fs::read_to_string(&path).unwrap();
                    for part in source.split("\"ph:").skip(1) {
                        let name = &part[..part.find('"').unwrap_or(0)];
                        let icon =
                            |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
                        if !name.is_empty() && name.chars().all(icon) {
                            names.insert(format!("ph:{name}"));
                        }
                    }
                }
            }
        }
        for icon in ["ph:file", "ph:chat", "ph:bookmark", "ph:trash", "ph:check"] {
            assert!(names.contains(icon), "{icon} among {names:?}");
        }
        // The reader commands' icons come from the shared registry, not from a literal here.
        for command in crate::shell::catalog::Command::ALL {
            names.insert(command.descriptor().2.to_owned());
        }
        for name in names {
            let svg = Assets.load(&name).unwrap();
            assert!(svg.is_some_and(|svg| svg.starts_with(b"<svg")), "{name}");
        }
    }

    #[test]
    fn only_navigation_helper_sets_the_pointer_cursor() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut pending = vec![root.clone()];
        let mut found = Vec::new();
        let pointer_call = concat!("cursor_pointer", "(");
        while let Some(dir) = pending.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    let name = path.strip_prefix(&root).unwrap();
                    let source = std::fs::read_to_string(&path).unwrap();
                    let helper_call = concat!(
                        "fn navigation_cursor<E: gpui::Styled>(element: E) -> E {\n",
                        "    element.cursor_pointer",
                        "()"
                    );
                    let source = if name == std::path::Path::new("ui/mod.rs") {
                        source.replacen(helper_call, "\n", 1)
                    } else {
                        source
                    };
                    for (line, text) in source.lines().enumerate() {
                        if text.contains(pointer_call) {
                            found.push(format!("{}:{}", name.display(), line + 1));
                        }
                    }
                }
            }
        }
        assert!(
            found.is_empty(),
            "pointer cursors outside the navigation helper: {found:?}"
        );
    }

    /// Every resizable panel edge goes through `ui::Sash` and every draggable page/frame handle
    /// gets its diagonal resize cursor through `ui::handle`.
    #[test]
    fn sash_and_handle_cursors_and_splitter_roles_have_one_owner() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut pending = vec![root.clone()];
        let mut bad_sash = Vec::new();
        let mut bad_handle = Vec::new();
        let sash_tokens = [
            concat!("CursorStyle::", "ResizeColumn"),
            concat!("CursorStyle::", "ResizeRow"),
            concat!("cursor_", "col_resize("),
            concat!("cursor_", "row_resize("),
            concat!("Role::", "Splitter"),
        ];
        let handle_tokens = [
            concat!("CursorStyle::", "ResizeUpLeftDownRight"),
            concat!("CursorStyle::", "ResizeUpRightDownLeft"),
            concat!("cursor_", "nwse_resize("),
            concat!("cursor_", "nesw_resize("),
        ];
        while let Some(dir) = pending.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path);
                    continue;
                }
                let name = path
                    .strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                if !name.ends_with(".rs") {
                    continue;
                }
                let source = std::fs::read_to_string(&path).unwrap();
                for (line, text) in source.lines().enumerate() {
                    if name != "ui/sash.rs" && sash_tokens.iter().any(|tok| text.contains(tok)) {
                        bad_sash.push(format!("{name}:{}", line + 1));
                    }
                    if name != "ui/handle.rs" && handle_tokens.iter().any(|tok| text.contains(tok))
                    {
                        bad_handle.push(format!("{name}:{}", line + 1));
                    }
                }
            }
        }
        assert!(
            bad_sash.is_empty(),
            "column/row resize cursors or splitter role outside ui/sash.rs: {bad_sash:?}"
        );
        assert!(
            bad_handle.is_empty(),
            "diagonal resize cursors outside ui/handle.rs: {bad_handle:?}"
        );
    }

    /// accesskit offers no Invoke for a button with a selected state, so Narrator and Voice
    /// Access cannot press it. Use `aria_toggled`, `aria_expanded`, the active descendant, or
    /// a choice role.
    #[test]
    fn no_button_has_a_selected_state() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut pending = vec![root.clone()];
        let mut found = Vec::new();
        while let Some(dir) = pending.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path);
                    continue;
                }
                let name = path
                    .strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                if !name.ends_with(".rs") {
                    continue;
                }
                // The last role written before a selected state is its element's.
                let mut button = false;
                let source = std::fs::read_to_string(&path).unwrap();
                for (line, text) in source.lines().enumerate() {
                    if let Some((_, role)) = text.split_once(".role(") {
                        button = role.contains("::Button)");
                    }
                    if button && text.contains(".aria_selected(") {
                        found.push(format!("{name}:{}", line + 1));
                    }
                }
            }
        }
        assert!(found.is_empty(), "buttons with a selected state: {found:?}");
    }

    fn ui_text_system() -> std::sync::Arc<dyn gpui::PlatformTextSystem> {
        #[cfg(target_os = "macos")]
        {
            std::sync::Arc::new(gpui_platform_apple::AppleTextSystem::new())
        }
        #[cfg(target_os = "windows")]
        {
            gpui_platform::current_platform(false).text_system()
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            gpui_platform::current_platform(true).text_system()
        }
    }

    fn glyph_has_ink(
        platform: &dyn gpui::PlatformTextSystem,
        font_id: gpui::FontId,
        glyph_id: gpui::GlyphId,
        is_emoji: bool,
    ) -> bool {
        let params = gpui::RenderGlyphParams {
            font_id,
            glyph_id,
            font_size: px(16.),
            subpixel_variant: gpui::point(0, 0),
            scale_factor: 1.0,
            is_emoji,
            subpixel_rendering: false,
            dilation: 0,
        };
        let Ok(bounds) = platform.glyph_raster_bounds(&params) else {
            return false;
        };
        if bounds.size.width.0 <= 0 || bounds.size.height.0 <= 0 {
            return false;
        }
        platform
            .rasterize_glyph(&params, bounds)
            .is_ok_and(|(_, bitmap)| bitmap.iter().any(|&pixel| pixel > 0))
    }

    /// Stable's family resolves to its own face in each weight Next uses, on
    /// each platform's text system (CI runs every desktop target).
    #[test]
    fn the_ui_font_is_stables_family_in_every_weight() {
        let platform = ui_text_system();
        let text = gpui::TextSystem::new(platform);
        text.add_fonts(fonts()).expect("the UI faces load");
        let face = |weight, style| {
            let font = gpui::Font {
                weight,
                style,
                ..gpui::font(FONT)
            };
            let id = text.resolve_font(&font);
            let family = text.get_font_for_id(id).map(|font| font.family.to_string());
            assert_eq!(family.as_deref(), Some(FONT), "{weight:?} {style:?}");
            let width = text.advance(id, px(100.), 'm').unwrap().width;
            (id, f32::from(width))
        };
        let normal = gpui::FontStyle::Normal;
        let faces: Vec<_> = [
            gpui::FontWeight::NORMAL,
            gpui::FontWeight::MEDIUM,
            gpui::FontWeight::SEMIBOLD,
            gpui::FontWeight::BOLD,
        ]
        .into_iter()
        .map(|weight| face(weight, normal))
        .collect();
        for pair in faces.windows(2) {
            assert_ne!(pair[0].0, pair[1].0, "one face per weight");
            assert!(pair[0].1 < pair[1].1, "heavier faces are wider: {faces:?}");
        }
        let italic = face(gpui::FontWeight::NORMAL, gpui::FontStyle::Italic);
        assert_ne!(italic.0, faces[0].0);
    }

    /// Every embedded UI face draws a visible `.notdef` box instead of a blank gap
    /// when a character is absent from both embedded and installed system fonts.
    #[test]
    fn the_ui_font_draws_a_visible_notdef_box_in_every_face() {
        let platform = ui_text_system();
        platform.add_fonts(fonts()).expect("the UI faces load");
        for (weight, style) in [
            (gpui::FontWeight::NORMAL, gpui::FontStyle::Normal),
            (gpui::FontWeight::MEDIUM, gpui::FontStyle::Normal),
            (gpui::FontWeight::SEMIBOLD, gpui::FontStyle::Normal),
            (gpui::FontWeight::BOLD, gpui::FontStyle::Normal),
            (gpui::FontWeight::NORMAL, gpui::FontStyle::Italic),
        ] {
            let font = gpui::Font {
                weight,
                style,
                ..gpui::font(FONT)
            };
            let font_id = platform.font_id(&font).expect("UI face resolves");
            // Ask for glyph zero directly. CoreText can otherwise draw LastResort.
            assert!(
                glyph_has_ink(&*platform, font_id, gpui::GlyphId(0), false),
                "blank .notdef in {weight:?} {style:?}"
            );
        }

        // End-to-end on Linux (where CoreText's LastResort does not exist): an unfonted
        // Plane 16 Private Use codepoint shapes to EVB Noto Sans's .notdef and paints ink.
        #[cfg(target_os = "linux")]
        {
            let regular = platform.font_id(&gpui::font(FONT)).unwrap();
            let line = platform.layout_line(
                "\u{10FFFD}",
                px(16.),
                &[gpui::FontRun {
                    len: "\u{10FFFD}".len(),
                    font_id: regular,
                }],
            );
            let run = line.runs.first().expect("shaped run");
            let glyph = run.glyphs.first().expect("shaped glyph");
            assert_eq!(run.font_id, regular, "expected fallback to EVB Noto Sans");
            assert_eq!(glyph.id, gpui::GlyphId(0), "expected .notdef glyph");
            assert!(
                glyph_has_ink(&*platform, run.font_id, glyph.id, glyph.is_emoji),
                "unfonted codepoint drew no ink"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_ui_font_keeps_controls_and_fillers_invisible() {
        let platform = ui_text_system();
        platform.add_fonts(fonts()).unwrap();
        let sample = "\u{0001}\t\n\u{000B}\u{000C}\r\u{001C}\u{001F}\u{007F}\u{0080}\u{0085}\u{009F}\
            \u{00AD}\u{034F}\u{061C}\u{115F}\u{1160}\u{180B}\u{180E}\u{180F}\
            \u{200B}\u{200C}\u{200D}\u{200E}\u{200F}\u{202A}\u{2060}\u{3164}\
            \u{FE00}\u{FE0F}\u{FEFF}\u{FFA0}\u{1BCA0}\u{1BCA3}\u{E0001}\u{E0100}";
        let regular = platform.font_id(&gpui::font(FONT)).unwrap();
        let line = platform.layout_line(
            sample,
            px(16.),
            &[gpui::FontRun {
                len: sample.len(),
                font_id: regular,
            }],
        );
        for run in &line.runs {
            for glyph in &run.glyphs {
                assert_ne!(
                    glyph.id,
                    gpui::GlyphId(0),
                    "invisible sample shaped to .notdef at byte {}",
                    glyph.index
                );
                assert!(
                    !glyph_has_ink(&*platform, run.font_id, glyph.id, glyph.is_emoji),
                    "invisible sample drew ink at byte {} (glyph {:?})",
                    glyph.index,
                    glyph.id
                );
            }
        }
    }

    #[gpui::test]
    fn the_library_follows_the_theme_and_locale(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let mut settings = Settings::load(None);
            settings.active.dark = true;
            cx.set_global(settings);
            install(cx);
            let theme = Theme::global(cx);
            assert!(theme.mode.is_dark());
            assert_eq!(theme.background, Colors::new(true).chrome);
            assert_eq!(theme.foreground, Colors::new(true).text);
            assert_eq!(theme.font_family.as_ref(), FONT);
        });
        cx.update(|cx| cx.update_global::<Settings, _>(|settings, _| settings.active.dark = false));
        cx.run_until_parked();
        cx.update(|cx| {
            let theme = Theme::global(cx);
            assert!(!theme.mode.is_dark());
            assert_eq!(theme.background, Colors::new(false).chrome);
            assert_eq!(&*gpui_component::locale(), "en");
        });
    }
}
