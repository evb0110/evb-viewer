//! A single settings writer for every window. The reader projects only the
//! preferences it implements, retaining the rest of the Electron object intact.
use super::{
    catalog::{LANGUAGES, Strings, language},
    unprotected_notice::{self, Silenced},
};
use crate::{
    assistant::consent,
    crash_report::{self, Consent},
    store::{fsio, gate},
};
use evb_updater::ReleaseTag;
use futures::channel::oneshot;
use gpui::{App, Global};
use serde_json::{Value, json};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

const VERSION: u64 = 2;
const MAX_SETTINGS: u64 = 4 << 20;
const MAX_AUTHOR_NAME_LENGTH: usize = 256;
pub const DEFAULT_ANNOTATION_COLOR: &str = "#ffd400";
#[cfg(test)]
pub const LABELS: &[&str] = &[
    "settings.language",
    "settings.theme",
    "settings.uiScale",
    "settings.defaultZoom",
    "settings.defaultScrollMode",
    "settings.rememberDocumentView",
    // M23: the two separate opt-ins of section 12.1, both off by default.
    "settings.assistantPanel",
    "settings.agentMcp",
    // Opens the External MCP setup guide (M23); not a preference.
    "settings.agentMcpSetupGuide",
    "common.close",
];
const SCALES: &[(&str, &str, f32)] = &[
    ("auto", "settings.uiScaleAuto", 1.0),
    ("compact", "settings.uiScaleCompact", 0.9),
    ("default", "settings.uiScaleDefault", 1.0),
    ("comfortable", "settings.uiScaleComfortable", 1.1),
    ("large", "settings.uiScaleLarge", 1.25),
];

/// Stable's `resolveAutoScale`: display scaling enlarges everything, and the automatic size takes
/// part of that back.
fn auto_scale(display: f32) -> f32 {
    if !display.is_finite() || display <= 1.0 {
        return 1.0;
    }
    (1.0 + (1.0 / display - 1.0) * 0.4).clamp(0.85, 1.0)
}

pub const ZOOMS: &[&str] = &["fit-width", "fit-height", "100", "125", "150"];

/// `defaultViewMode` (`packages/contracts/settings.ts`, handoff 4 for B3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(
    dead_code,
    reason = "C8 storage handoff for Tracks A, B, C and C8 Settings page"
)]
pub enum ViewMode {
    #[default]
    Single,
    Facing,
    FacingFirstSingle,
}

#[allow(
    dead_code,
    reason = "C8 storage handoff for Tracks A, B, C and C8 Settings page"
)]
impl ViewMode {
    pub const ALL: [Self; 3] = [Self::Single, Self::Facing, Self::FacingFirstSingle];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Single => "single",
            Self::Facing => "facing",
            Self::FacingFirstSingle => "facing-first-single",
        }
    }

    pub fn from_json_str(value: &str) -> Option<Self> {
        match value {
            "single" => Some(Self::Single),
            "facing" => Some(Self::Facing),
            "facing-first-single" => Some(Self::FacingFirstSingle),
            _ => None,
        }
    }
}

/// `tabMemoryPolicy` (`packages/contracts/settings.ts`, handoff 4 for B2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(
    dead_code,
    reason = "C8 storage handoff for Tracks A, B, C and C8 Settings page"
)]
pub enum TabMemoryPolicy {
    #[default]
    Conservative,
    Aggressive,
}

#[allow(
    dead_code,
    reason = "C8 storage handoff for Tracks A, B, C and C8 Settings page"
)]
impl TabMemoryPolicy {
    pub const ALL: [Self; 2] = [Self::Conservative, Self::Aggressive];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Conservative => "conservative",
            Self::Aggressive => "aggressive",
        }
    }

    pub fn from_json_str(value: &str) -> Option<Self> {
        match value {
            "conservative" => Some(Self::Conservative),
            "aggressive" => Some(Self::Aggressive),
            _ => None,
        }
    }
}

/// `performanceMode` (`packages/contracts/settings.ts`, handoff 4 for B2/B4).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(
    dead_code,
    reason = "C8 storage handoff for Tracks A, B, C and C8 Settings page"
)]
pub enum PerformanceMode {
    #[default]
    Auto,
    Low,
    Medium,
    High,
}

#[allow(
    dead_code,
    reason = "C8 storage handoff for Tracks A, B, C and C8 Settings page"
)]
impl PerformanceMode {
    pub const ALL: [Self; 4] = [Self::Auto, Self::Low, Self::Medium, Self::High];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    pub fn from_json_str(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            _ => None,
        }
    }
}

/// `penPressure` (`packages/contracts/settings.ts`, handoff 4 for A7; pressure rendering stays
/// out under D28, while storage preserves the Stable preference key).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PenPressure {
    Off,
    #[default]
    Normal,
    Strong,
}

impl PenPressure {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Normal => "normal",
            Self::Strong => "strong",
        }
    }

    pub fn from_json_str(value: &str) -> Option<Self> {
        match value {
            "off" => Some(Self::Off),
            "normal" => Some(Self::Normal),
            "strong" => Some(Self::Strong),
            _ => None,
        }
    }
}

/// Maximum number of recently used custom colours remembered for the colour picker.
pub const MAX_RECENT_ANNOTATION_COLORS: usize = 9;

/// Normalizes a `#rrggbb` hex color string, falling back to `DEFAULT_ANNOTATION_COLOR`.
pub fn normalize_annotation_color(raw: &str) -> String {
    normalize_hex_color_opt(raw).unwrap_or_else(|| DEFAULT_ANNOTATION_COLOR.to_owned())
}

/// Parses a strict `#rrggbb` hex color string (trimmed) into packed 24-bit `0x00rrggbb`.
pub(crate) fn parse_hex_rrggbb(raw: &str) -> Option<u32> {
    parse_hex_rrggbb_exact(raw.trim())
}

/// Parses an untrimmed strict `#rrggbb` hex color string into packed 24-bit `0x00rrggbb`.
pub(crate) fn parse_hex_rrggbb_exact(raw: &str) -> Option<u32> {
    let digits = raw.strip_prefix('#')?;
    (digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| u32::from_str_radix(digits, 16).ok())
        .flatten()
}

pub(crate) fn normalize_hex_color_opt(raw: &str) -> Option<String> {
    parse_hex_rrggbb(raw).map(|rgb| format!("#{rgb:06x}"))
}

/// Parses a strict `#rgb` or `#rrggbb` hex color string into packed 24-bit `0x00rrggbb`.
pub(crate) fn parse_hex_rgb(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    if let Some(rgb) = parse_hex_rrggbb_exact(trimmed) {
        return Some(rgb);
    }
    let digits = trimmed.strip_prefix('#')?;
    if digits.len() != 3 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut value = 0_u32;
    for b in digits.bytes() {
        let nibble = char::from(b).to_digit(16)?;
        value = (value << 8) | (nibble << 4) | nibble;
    }
    Some(value)
}

/// Normalizes a strict `#rgb` or `#rrggbb` hex color string into lowercase `#rrggbb`.
pub(crate) fn normalize_hex_rgb_opt(raw: &str) -> Option<String> {
    parse_hex_rgb(raw).map(|rgb| format!("#{rgb:06x}"))
}

/// Normalizes, deduplicates (keeping earliest occurrence), and caps a recent-colour list.
pub(crate) fn normalize_recent_annotation_colors(
    raw: impl IntoIterator<Item = String>,
) -> Vec<String> {
    let mut out = Vec::new();
    for item in raw {
        if let Some(hex) = normalize_hex_color_opt(&item)
            && !out.contains(&hex)
        {
            out.push(hex);
            if out.len() >= MAX_RECENT_ANNOTATION_COLORS {
                break;
            }
        }
    }
    out
}

fn clamp_finite(value: Option<f64>, default: f64, min: f64, max: f64) -> f64 {
    match value {
        Some(v) if v.is_finite() => v.clamp(min, max),
        _ => default,
    }
}

/// Persisted annotation tool styles (`annotationStyles` in `settings.json`, ED-39 / handoff 4 for
/// Track A). Defaults and ranges follow `app/constants/annotationDefaults.ts`.
/// `highlight_color`, `underline_color`, `strikethrough_color`, `squiggly_color`, `ink_color`, and
/// `shape_color` are `None` when unset (inheriting `default_annotation_color`).
/// `shape_fill_color` is `None` for transparent.
#[derive(Clone, Debug, PartialEq)]
#[allow(dead_code, reason = "C8 storage handoff for Track A (A4 ED-06/ED-39)")]
pub struct AnnotationStyles {
    pub highlight_color: Option<String>,
    pub underline_color: Option<String>,
    pub strikethrough_color: Option<String>,
    pub squiggly_color: Option<String>,
    pub ink_color: Option<String>,
    pub shape_color: Option<String>,
    pub note_color: String,
    pub text_color: String,
    pub shape_fill_color: Option<String>,
    pub highlight_opacity: f64,
    pub underline_opacity: f64,
    pub strikethrough_opacity: f64,
    pub squiggly_opacity: f64,
    pub ink_opacity: f64,
    pub shape_opacity: f64,
    pub ink_thickness: f64,
    pub text_size: f64,
    pub shape_stroke_width: f64,
}

impl Default for AnnotationStyles {
    fn default() -> Self {
        Self {
            highlight_color: None,
            underline_color: None,
            strikethrough_color: None,
            squiggly_color: None,
            ink_color: None,
            shape_color: None,
            note_color: "#f59e0b".to_owned(),
            text_color: "#111827".to_owned(),
            shape_fill_color: None,
            highlight_opacity: 0.35,
            underline_opacity: 0.8,
            strikethrough_opacity: 0.7,
            squiggly_opacity: 0.7,
            ink_opacity: 0.9,
            shape_opacity: 1.0,
            ink_thickness: 1.0,
            text_size: 22.0,
            shape_stroke_width: 2.0,
        }
    }
}

impl AnnotationStyles {
    /// Lets every tool that can inherit the default colour do so. Says whether one had its own.
    fn forget_inherited_colors(&mut self) -> bool {
        let mut had = false;
        for color in [
            &mut self.highlight_color,
            &mut self.underline_color,
            &mut self.strikethrough_color,
            &mut self.squiggly_color,
            &mut self.ink_color,
            &mut self.shape_color,
        ] {
            had |= color.take().is_some();
        }
        had
    }

    pub fn normalized(self) -> Self {
        let defaults = Self::default();
        let opt = |c: Option<String>| c.and_then(|s| normalize_hex_color_opt(&s));
        let fill = self
            .shape_fill_color
            .filter(|s| !s.trim().eq_ignore_ascii_case("transparent"))
            .and_then(|s| normalize_hex_color_opt(&s));
        Self {
            highlight_color: opt(self.highlight_color),
            underline_color: opt(self.underline_color),
            strikethrough_color: opt(self.strikethrough_color),
            squiggly_color: opt(self.squiggly_color),
            ink_color: opt(self.ink_color),
            shape_color: opt(self.shape_color),
            note_color: normalize_hex_color_opt(&self.note_color).unwrap_or(defaults.note_color),
            text_color: normalize_hex_color_opt(&self.text_color).unwrap_or(defaults.text_color),
            shape_fill_color: fill,
            highlight_opacity: clamp_finite(
                Some(self.highlight_opacity),
                defaults.highlight_opacity,
                0.0,
                1.0,
            ),
            underline_opacity: clamp_finite(
                Some(self.underline_opacity),
                defaults.underline_opacity,
                0.0,
                1.0,
            ),
            strikethrough_opacity: clamp_finite(
                Some(self.strikethrough_opacity),
                defaults.strikethrough_opacity,
                0.0,
                1.0,
            ),
            squiggly_opacity: clamp_finite(
                Some(self.squiggly_opacity),
                defaults.squiggly_opacity,
                0.0,
                1.0,
            ),
            ink_opacity: clamp_finite(Some(self.ink_opacity), defaults.ink_opacity, 0.0, 1.0),
            shape_opacity: clamp_finite(Some(self.shape_opacity), defaults.shape_opacity, 0.0, 1.0),
            ink_thickness: clamp_finite(
                Some(self.ink_thickness),
                defaults.ink_thickness,
                STROKE_WIDTH_MIN,
                STROKE_WIDTH_MAX,
            ),
            text_size: clamp_finite(
                Some(self.text_size),
                defaults.text_size,
                TEXT_SIZE_MIN,
                TEXT_SIZE_MAX,
            ),
            shape_stroke_width: clamp_finite(
                Some(self.shape_stroke_width),
                defaults.shape_stroke_width,
                STROKE_WIDTH_MIN,
                STROKE_WIDTH_MAX,
            ),
        }
    }

    fn from_json(value: &Value) -> Self {
        let Some(obj) = value.as_object() else {
            return Self::default();
        };
        let defaults = Self::default();
        let opt_color = |key: &str| {
            obj.get(key)
                .and_then(Value::as_str)
                .and_then(normalize_hex_color_opt)
        };
        let fill_color = obj
            .get("shapeFillColor")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().eq_ignore_ascii_case("transparent"))
            .and_then(normalize_hex_color_opt);
        Self {
            highlight_color: opt_color("highlightColor"),
            underline_color: opt_color("underlineColor"),
            strikethrough_color: opt_color("strikethroughColor"),
            squiggly_color: opt_color("squigglyColor"),
            ink_color: opt_color("inkColor"),
            shape_color: opt_color("shapeColor"),
            note_color: opt_color("noteColor").unwrap_or(defaults.note_color),
            text_color: opt_color("textColor").unwrap_or(defaults.text_color),
            shape_fill_color: fill_color,
            highlight_opacity: clamp_finite(
                obj.get("highlightOpacity").and_then(Value::as_f64),
                defaults.highlight_opacity,
                0.0,
                1.0,
            ),
            underline_opacity: clamp_finite(
                obj.get("underlineOpacity").and_then(Value::as_f64),
                defaults.underline_opacity,
                0.0,
                1.0,
            ),
            strikethrough_opacity: clamp_finite(
                obj.get("strikethroughOpacity").and_then(Value::as_f64),
                defaults.strikethrough_opacity,
                0.0,
                1.0,
            ),
            squiggly_opacity: clamp_finite(
                obj.get("squigglyOpacity").and_then(Value::as_f64),
                defaults.squiggly_opacity,
                0.0,
                1.0,
            ),
            ink_opacity: clamp_finite(
                obj.get("inkOpacity").and_then(Value::as_f64),
                defaults.ink_opacity,
                0.0,
                1.0,
            ),
            shape_opacity: clamp_finite(
                obj.get("shapeOpacity").and_then(Value::as_f64),
                defaults.shape_opacity,
                0.0,
                1.0,
            ),
            ink_thickness: clamp_finite(
                obj.get("inkThickness").and_then(Value::as_f64),
                defaults.ink_thickness,
                STROKE_WIDTH_MIN,
                STROKE_WIDTH_MAX,
            ),
            text_size: clamp_finite(
                obj.get("textSize").and_then(Value::as_f64),
                defaults.text_size,
                TEXT_SIZE_MIN,
                TEXT_SIZE_MAX,
            ),
            shape_stroke_width: clamp_finite(
                obj.get("shapeStrokeWidth").and_then(Value::as_f64),
                defaults.shape_stroke_width,
                STROKE_WIDTH_MIN,
                STROKE_WIDTH_MAX,
            ),
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "highlightColor": self.highlight_color,
            "underlineColor": self.underline_color,
            "strikethroughColor": self.strikethrough_color,
            "squigglyColor": self.squiggly_color,
            "inkColor": self.ink_color,
            "shapeColor": self.shape_color,
            "noteColor": self.note_color,
            "textColor": self.text_color,
            "shapeFillColor": self.shape_fill_color,
            "highlightOpacity": self.highlight_opacity,
            "underlineOpacity": self.underline_opacity,
            "strikethroughOpacity": self.strikethrough_opacity,
            "squigglyOpacity": self.squiggly_opacity,
            "inkOpacity": self.ink_opacity,
            "shapeOpacity": self.shape_opacity,
            "inkThickness": self.ink_thickness,
            "textSize": self.text_size,
            "shapeStrokeWidth": self.shape_stroke_width,
        })
    }
}

/// Shared annotation stroke-width and text-size limits (matching `native/pdf-page-ops`).
pub const STROKE_WIDTH_MIN: f64 = 0.5;
pub const STROKE_WIDTH_MAX: f64 = 200.0;
pub const TEXT_SIZE_MIN: f64 = 4.0;
pub const TEXT_SIZE_MAX: f64 = 512.0;

/// Shared upper bound for resizable docked side panels (dynamically clamped to pane width).
pub const PANEL_WIDTH_MAX: f64 = 1200.0;

/// Sidebar width bounds (`SIDEBAR.MIN_WIDTH`, `DEFAULT_WIDTH`, W34).
pub const SIDEBAR_WIDTH_MIN: f64 = 220.0;
pub const SIDEBAR_WIDTH_MAX: f64 = PANEL_WIDTH_MAX;
pub const SIDEBAR_WIDTH_DEFAULT: f64 = 272.0;

/// Assistant panel width bounds (`320..=PANEL_WIDTH_MAX`, `24 rem` default = 384 px).
pub const ASSISTANT_WIDTH_MIN: f64 = 320.0;
pub const ASSISTANT_WIDTH_MAX: f64 = PANEL_WIDTH_MAX;
pub const ASSISTANT_WIDTH_DEFAULT: f64 = 384.0;

pub fn clamp_panel_width(value: Option<f64>, min: f64, max: f64, default: f64) -> f64 {
    match value {
        Some(v) if v.is_finite() && v > 0.0 => v.round().clamp(min, max),
        _ => default,
    }
}

/// `defaultViewerPrompt` in Next's `settings.json`: tracks interactive profile starts and
/// "Not Now" toast dismissals (time and count) beside `suppressDefaultViewerPrompt`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DefaultViewerPromptState {
    pub starts: u32,
    pub dismissals: u32,
    pub last_dismissed_at_ms: Option<i64>,
    pub takeover_receipt: Option<String>,
}

impl DefaultViewerPromptState {
    fn from_json(value: &Value) -> Self {
        let Some(obj) = value.as_object() else {
            return Self::default();
        };
        let starts = obj
            .get("starts")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        let dismissals = obj
            .get("dismissals")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        let last_dismissed_at_ms = obj.get("lastDismissedAtMs").and_then(Value::as_i64);
        let takeover_receipt = obj
            .get("takeoverReceipt")
            .and_then(|v| v.as_str().filter(|id| !id.is_empty()).map(str::to_owned));
        Self {
            starts,
            dismissals,
            last_dismissed_at_ms,
            takeover_receipt,
        }
    }

    fn to_json(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("starts".to_owned(), self.starts.into());
        obj.insert("dismissals".to_owned(), self.dismissals.into());
        if let Some(ts) = self.last_dismissed_at_ms {
            obj.insert("lastDismissedAtMs".to_owned(), ts.into());
        }
        if let Some(id) = &self.takeover_receipt {
            obj.insert("takeoverReceipt".to_owned(), id.clone().into());
        }
        Value::Object(obj)
    }
}

#[derive(Clone)]
#[allow(
    dead_code,
    reason = "C8 storage handoff fields read by Tracks A, B, C and C8 Settings page"
)]
pub struct Preferences {
    pub strings: Strings,
    pub dark: bool,
    pub continuous: bool,
    pub zoom: usize,
    /// `defaultViewMode`: `"single"` | `"facing"` | `"facing-first-single"` (B3).
    pub default_view_mode: ViewMode,
    /// `equalizePageWidths`: scale mixed-size pages to a common width (B3).
    pub equalize_page_widths: bool,
    /// `defaultAnnotationColor`: lowercase `#rrggbb`, default `#ffd400` (A4).
    pub default_annotation_color: String,
    /// `annotationStyles`: persisted tool style defaults (A4 ED-06/ED-39).
    pub annotation_styles: AnnotationStyles,
    /// `recentAnnotationColors`: most recently chosen `#rrggbb` colours in the colour picker.
    pub recent_annotation_colors: Vec<String>,
    /// `authorName`: default author stamped on new annotations, falling back to the OS user (W25).
    pub author_name: String,
    /// `reopenWhereLeft`: a normal open starts where the reader left the same bytes, unless switched off.
    /// Electron wrote its `rememberDocumentView: false` for everyone, so that is no choice.
    pub remember_view: bool,
    /// `systemTitleBar`: use OS window decorations instead of the drawn title bar (C2).
    pub system_title_bar: bool,
    /// `tabMemoryPolicy`: `"conservative"` | `"aggressive"` (B2).
    pub tab_memory_policy: TabMemoryPolicy,
    /// `performanceMode`: `"auto"` | `"low"` | `"medium"` | `"high"` (B2/B4).
    pub performance_mode: PerformanceMode,
    /// `optimizePdfOnSaveAs`: run Optimize policy on Save As (B5).
    pub optimize_pdf_on_save_as: bool,
    /// `assistantPanelEnabled`: the in-app assistant (M23).
    pub assistant: bool,
    /// `agentMcpEnabled`: the external MCP server (M23).
    pub agent_mcp: bool,
    /// The saves of a protected PDF that do not ask first (M18).
    pub unprotected_silenced: Silenced,
    /// `usageCountEnabled`: the anonymous daily count of `assistant::usage`, on by default.
    pub usage_count: bool,
    /// `clientDiagnosticsPreference`: what the user answered about `crash_report`.
    pub error_reports: Consent,
    /// `suppressDefaultViewerPrompt`: never ask again to set EVB Viewer Next as default.
    pub suppress_default_viewer_prompt: bool,
    /// `defaultViewerPrompt`: start count plus dismissal count and timestamp for the default-app offer.
    pub default_viewer_prompt: DefaultViewerPromptState,
    /// `penTabletMode`: pen draws while mouse selects (A7).
    pub pen_tablet_mode: bool,
    /// `annotationKeepActive`: keep the armed annotation tool active after creating an annotation.
    pub annotation_keep_active: bool,
    /// `penPressure`: `"off"` | `"normal"` | `"strong"` (A7 storage).
    #[allow(
        dead_code,
        reason = "Stable preference retained without a pressure control"
    )]
    pub pen_pressure: PenPressure,
    /// `sidebarWidth`: persisted sidebar width in logical pixels (220..=520, default 272, W34).
    pub sidebar_width: f64,
    /// `lastOcrLanguages`: the languages of the last OCR started in any file, primary first. Empty
    /// before the first one.
    pub ocr_languages: Vec<&'static str>,
    /// `assistantWidth`: persisted assistant panel width in logical pixels (240..=560, default 384, W34).
    pub assistant_width: f64,
    scale: usize,
    /// Whether the automatic size makes up for the display scale: on Windows only, as in Stable.
    /// Tests lay out the same on every platform.
    follows_display: bool,
    /// The display scale of the window being drawn or handling input; `follow_display` sets it.
    /// Windows draw one at a time, so each gets the size for its own display.
    display_scale: std::cell::Cell<f32>,
    #[cfg(test)]
    scale_override: Option<f32>,
}

pub(crate) fn os_username() -> String {
    let raw = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_default();
    let trimmed = raw.trim();
    if !trimmed.is_empty() {
        return trimmed.chars().take(MAX_AUTHOR_NAME_LENGTH).collect();
    }
    #[cfg(unix)]
    {
        // SAFETY: `getpwuid` returns a pointer to static libc storage; copy out immediately.
        let name = unsafe {
            let pw = libc::getpwuid(libc::geteuid());
            (!pw.is_null() && !(*pw).pw_name.is_null()).then(|| {
                std::ffi::CStr::from_ptr((*pw).pw_name)
                    .to_string_lossy()
                    .trim()
                    .chars()
                    .take(MAX_AUTHOR_NAME_LENGTH)
                    .collect::<String>()
            })
        };
        if let Some(name) = name.filter(|s| !s.is_empty()) {
            return name;
        }
    }
    String::new()
}

#[cfg(test)]
fn next(value: usize, delta: isize, len: usize) -> usize {
    (value as isize + delta).rem_euclid(len as isize) as usize
}

impl Preferences {
    fn from_json(data: &Value) -> Self {
        let author_name = data["authorName"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(MAX_AUTHOR_NAME_LENGTH).collect())
            .unwrap_or_else(os_username);
        let default_annotation_color = data["defaultAnnotationColor"]
            .as_str()
            .map(normalize_annotation_color)
            .unwrap_or_else(|| DEFAULT_ANNOTATION_COLOR.to_owned());
        Self {
            strings: Strings::new(language(data["locale"].as_str().unwrap_or_default())),
            dark: data["theme"] == "dark",
            continuous: data["defaultContinuousScroll"].as_bool().unwrap_or(true),
            zoom: ZOOMS
                .iter()
                .position(|&id| data["defaultZoomPreset"] == id)
                .unwrap_or(0),
            default_view_mode: data["defaultViewMode"]
                .as_str()
                .and_then(ViewMode::from_json_str)
                .unwrap_or_default(),
            equalize_page_widths: data["equalizePageWidths"] == true,
            default_annotation_color,
            annotation_styles: AnnotationStyles::from_json(&data["annotationStyles"]),
            recent_annotation_colors: normalize_recent_annotation_colors(
                data["recentAnnotationColors"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned),
            ),
            author_name,
            remember_view: data["reopenWhereLeft"].as_bool().unwrap_or(true),
            system_title_bar: data["systemTitleBar"] == true,
            tab_memory_policy: data["tabMemoryPolicy"]
                .as_str()
                .and_then(TabMemoryPolicy::from_json_str)
                .unwrap_or_default(),
            performance_mode: data["performanceMode"]
                .as_str()
                .and_then(PerformanceMode::from_json_str)
                .unwrap_or_default(),
            optimize_pdf_on_save_as: data["optimizePdfOnSaveAs"] == true,
            assistant: data["assistantPanelEnabled"] == true,
            agent_mcp: consent::given(data),
            unprotected_silenced: unprotected_notice::read(data, consent::is_next()),
            usage_count: crate::assistant::usage::State::from_settings(data).enabled,
            error_reports: Consent::from_settings(data),
            suppress_default_viewer_prompt: data["suppressDefaultViewerPrompt"] == true,
            default_viewer_prompt: DefaultViewerPromptState::from_json(
                &data["defaultViewerPrompt"],
            ),
            pen_tablet_mode: data["penTabletMode"] == true,
            annotation_keep_active: data["annotationKeepActive"] == true,
            pen_pressure: data["penPressure"]
                .as_str()
                .and_then(PenPressure::from_json_str)
                .unwrap_or_default(),
            sidebar_width: clamp_panel_width(
                data["sidebarWidth"].as_f64(),
                SIDEBAR_WIDTH_MIN,
                SIDEBAR_WIDTH_MAX,
                SIDEBAR_WIDTH_DEFAULT,
            ),
            ocr_languages: crate::ocr::registry::known(
                data["lastOcrLanguages"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str),
            ),
            assistant_width: clamp_panel_width(
                data["assistantWidth"].as_f64(),
                ASSISTANT_WIDTH_MIN,
                ASSISTANT_WIDTH_MAX,
                ASSISTANT_WIDTH_DEFAULT,
            ),
            scale: SCALES
                .iter()
                .position(|(id, _, _)| data["uiScale"] == *id)
                .unwrap_or(0),
            follows_display: cfg!(all(windows, not(test))),
            display_scale: std::cell::Cell::new(1.0),
            #[cfg(test)]
            scale_override: None,
        }
    }

    pub fn scale(&self) -> f32 {
        #[cfg(test)]
        if let Some(scale) = self.scale_override {
            return scale;
        }
        match SCALES[self.scale] {
            ("auto", ..) if self.follows_display => auto_scale(self.display_scale.get()),
            (_, _, scale) => scale,
        }
    }

    /// Lets a test take part in what only Windows does.
    #[cfg(test)]
    pub fn follow_display_for_test(&mut self) {
        self.follows_display = true;
    }

    #[cfg(test)]
    pub fn set_scale_override_for_test(&mut self, scale: Option<f32>) {
        self.scale_override = scale;
    }

    pub fn scale_id(&self) -> &'static str {
        SCALES[self.scale].0
    }

    #[cfg(test)]
    pub fn value(&self, row: usize) -> &str {
        let key = match row {
            0 => return LANGUAGES[self.strings.language].1,
            1 if self.dark => "settings.themeDark",
            1 => "settings.themeLight",
            2 => SCALES[self.scale].1,
            3 => match self.zoom {
                0 => "zoom.fitWidth",
                1 => "zoom.fitHeight",
                2 => return "100%",
                3 => return "125%",
                _ => return "150%",
            },
            4 if self.continuous => "settings.scrollContinuous",
            4 => "settings.scrollPageByPage",
            5 => return if self.remember_view { "✓" } else { "—" },
            6 => return if self.assistant { "✓" } else { "—" },
            7 => return if self.agent_mcp { "✓" } else { "—" },
            8 => return "›",
            _ => return "",
        };
        self.strings.text(key)
    }

    #[cfg(test)]
    fn change(&mut self, row: usize, delta: isize) {
        match row {
            0 => self.strings = Strings::new(next(self.strings.language, delta, LANGUAGES.len())),
            1 => self.dark = !self.dark,
            2 => self.scale = next(self.scale, delta, SCALES.len()),
            3 => self.zoom = next(self.zoom, delta, ZOOMS.len()),
            4 => self.continuous = !self.continuous,
            5 => self.remember_view = !self.remember_view,
            6 => self.assistant = !self.assistant,
            7 => self.agent_mcp = !self.agent_mcp,
            _ => {}
        }
    }

    fn migrate(data: &mut Value) {
        // The v1 to v2 migration in contracts/settings.ts supplies these
        // two defaults. Leave a mixed client its other preferences intact.
        if data["version"].as_f64() != Some(VERSION as f64) {
            if data["performanceMode"].is_null() {
                data["performanceMode"] = "auto".into();
            }
            if data["tabMemoryPolicy"].is_null() {
                data["tabMemoryPolicy"] = "conservative".into();
            }
        }
        data["version"] = VERSION.into();
    }

    #[cfg(test)]
    fn patch(&self, data: &mut Value, row: usize) {
        Self::migrate(data);
        match row {
            0 => data["locale"] = LANGUAGES[self.strings.language].0.into(),
            1 => data["theme"] = if self.dark { "dark" } else { "light" }.into(),
            2 => data["uiScale"] = SCALES[self.scale].0.into(),
            3 => data["defaultZoomPreset"] = ZOOMS[self.zoom].into(),
            4 => data["defaultContinuousScroll"] = self.continuous.into(),
            5 => data["reopenWhereLeft"] = self.remember_view.into(),
            6 => data["assistantPanelEnabled"] = self.assistant.into(),
            7 => consent::record(data, self.agent_mcp),
            _ => {}
        }
    }
}

#[derive(Clone)]
pub enum UpdateEdit {
    Skip(ReleaseTag),
    Nightly(bool),
}

/// Typed edits for preferences Next keeps in `settings.json` (C8 storage PR,
/// handoff 4). Excludes `clientDiagnosticsPreference`
/// (W13, section 5).
#[derive(Clone, Debug, PartialEq)]
#[allow(
    dead_code,
    reason = "C8 storage handoff for Tracks A, B, C and C8 Settings page"
)]
pub enum PreferenceEdit {
    Locale(usize),
    Dark(bool),
    UiScale(usize),
    DefaultZoomPreset(usize),
    DefaultViewMode(ViewMode),
    DefaultContinuousScroll(bool),
    RememberDocumentView(bool),
    EqualizePageWidths(bool),
    DefaultAnnotationColor(String),
    AnnotationStyles(Box<AnnotationStyles>),
    RememberAnnotationColor(String),
    AuthorName(String),
    SystemTitleBar(bool),
    TabMemoryPolicy(TabMemoryPolicy),
    PerformanceMode(PerformanceMode),
    OptimizePdfOnSaveAs(bool),
    AssistantPanelEnabled(bool),
    SuppressUnencryptedSaveNotice(bool),
    UsageCount(bool),
    ErrorReports(Consent),
    SuppressDefaultViewerPrompt(bool),
    DefaultViewerPrompt(DefaultViewerPromptState, bool),
    PenTabletMode(bool),
    AnnotationKeepActive(bool),
    SidebarWidth(f64),
    AssistantWidth(f64),
}

impl UpdateEdit {
    fn apply(&self, data: &mut Value) {
        Preferences::migrate(data);
        match self {
            Self::Skip(tag) => data["skippedUpdateVersion"] = tag.version().into(),
            Self::Nightly(on) => {
                data["updateChannel"] = if *on { "nightly" } else { "stable" }.into()
            }
        }
    }
}

struct Proposed {
    edit: UpdateEdit,
    done: oneshot::Sender<bool>,
}

/// A startup notice produced while loading `settings.json` (W24).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartupNotice {
    /// A corrupt or newer-version file was quarantined (with the quarantine path when the rename
    /// succeeded) and defaults were restored.
    Recovered(Option<PathBuf>),
    /// The system refused access to the file, which was left untouched.
    StorageUnavailable,
    /// The file could not be used for another reason, such as its size, and was left untouched.
    FileUnusable,
}

/// The three independent choices that can hold a restart.
#[derive(Clone, Copy, Default)]
struct Privacy {
    usage_count: bool,
    error_reports: bool,
    agent_mcp: bool,
}

pub struct Settings {
    pub active: Preferences,
    pub error: Option<&'static str>,
    pub error_detail: Option<String>,
    startup_notice: Option<StartupNotice>,
    profile: Option<PathBuf>,
    path: Option<PathBuf>,
    data: Value,
    /// The bytes we can replace, even if their directory flush failed.
    saved: Option<Vec<u8>>,
    writable: bool,
    /// `active.usage_count` for a count about to go out on another thread.
    usage_consent: Arc<AtomicBool>,
    // A writer owns exactly one snapshot. Edits during its write are
    // coalesced into a single follow-up against the resulting bytes.
    pub saving: bool,
    pending: bool,
    /// Pending JSON held apart from the no-consent defaults while the profile is unreadable.
    deferred: Option<Value>,
    /// Explicit local refusals until a successful flush contains them.
    refused: Privacy,
    installed_mcp: bool,
    pending_placement: Option<super::placement::Placement>,
    proposed: Option<Proposed>,
    /// Waiters awaiting every pending edit (including those queued during a flush) to settle (W26).
    waiters: Vec<oneshot::Sender<bool>>,
}

impl Global for Settings {}

fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    use io::Read;
    let bytes = crate::store::replace::read_recovered(path, || {
        let meta = path.symlink_metadata()?;
        if !meta.is_file() || meta.len() > MAX_SETTINGS {
            return Err(io::Error::other("invalid settings file"));
        }
        let mut bytes = Vec::new();
        fs::File::open(path)?
            .take(MAX_SETTINGS + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_SETTINGS {
            return Err(io::Error::other("settings file grew"));
        }
        Ok(bytes)
    })?;
    // A disconnected profile is not a first start. Listing it may be forbidden.
    if bytes.is_none() && !fs::metadata(path.parent().expect("profile directory"))?.is_dir() {
        return Err(io::Error::other("invalid profile directory"));
    }
    Ok(bytes)
}

fn write(path: &Path, before: Option<&[u8]>, bytes: &[u8]) -> Result<(), fsio::AtomicWriteError> {
    use fsio::AtomicWriteError::{AfterReplace, BeforeReplace};
    let current = read(path).map_err(BeforeReplace)?;
    if before == Some(bytes)
        && current.as_deref() == before
        && fs::File::options()
            .write(true)
            .open(path)
            .and_then(|file| fsio::sync_file(&file))
            .is_ok()
    {
        return fsio::sync_dir(path.parent().expect("profile directory")).map_err(AfterReplace);
    }
    if current.as_deref() != before {
        return Err(BeforeReplace(io::Error::other(
            "settings changed outside this session",
        )));
    }
    fsio::write_atomic_checked(path, bytes)
}

/// Moves a damaged profile file aside as `<file>.<ms>.corrupt`.
pub(crate) fn quarantine_corrupt_file(path: &Path) -> io::Result<PathBuf> {
    let _write = gate::write()?;
    let aside = aside(path);
    fs::rename(path, &aside)?;
    Ok(aside)
}

/// A free name for a damaged profile file.
fn aside(path: &Path) -> PathBuf {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    for attempt in 0u32.. {
        let suffix = if attempt == 0 {
            format!("{now_ms}.corrupt")
        } else {
            format!("{now_ms}.{attempt}.corrupt")
        };
        let candidate = PathBuf::from(format!("{}.{suffix}", path.display()));
        if fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
    }
    unreachable!("attempt counter is unbounded")
}

/// Stands in for settings that cannot be read, in memory and as the new file.
/// The user may have refused what is on by default, so unreadable means no consent.
fn unreadable(nightly: Option<bool>) -> Value {
    let mut data = json!({
        "version": VERSION,
        "usageCountEnabled": false,
        "clientDiagnosticsPreference": "denied",
    });
    if let Some(on) = nightly {
        UpdateEdit::Nightly(on).apply(&mut data);
    }
    data
}

impl Settings {
    /// Non-mutating schema predicate shared with the one-time Stable importer: accepts a JSON
    /// object unless its `version` is a number above `VERSION`. As in `migrateSettings`, any other
    /// value there counts as the first version.
    pub(crate) fn is_supported_schema(data: &Value) -> bool {
        data.is_object()
            && data["version"]
                .as_f64()
                .is_none_or(|version| version <= VERSION as f64)
    }

    pub fn load(profile: Option<&Path>) -> Self {
        Self::load_profile(profile, None)
    }

    fn load_profile(profile: Option<&Path>, nightly: Option<bool>) -> Self {
        let profile = profile.map(Path::to_path_buf);
        let path = profile.as_deref().map(|dir| dir.join("settings.json"));
        let Some(file) = path.as_deref() else {
            return Self::from_state(profile, None, json!({}), None, None, None, None, true);
        };
        let bytes = match read(file) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                return Self::from_state(profile, path, json!({}), None, None, None, None, true);
            }
            Err(error) => {
                let detail = format!("{}: {error}", file.display());
                crate::app_log::error(&format!("cannot read settings: {detail}"));
                let (key, notice) = match error.kind() {
                    io::ErrorKind::PermissionDenied => (
                        "errors.settings.storageUnavailable",
                        StartupNotice::StorageUnavailable,
                    ),
                    _ => ("errors.settings.fileUnusable", StartupNotice::FileUnusable),
                };
                // Leave the file untouched on transient I/O or permission errors (W24).
                return Self::from_state(
                    profile,
                    path,
                    unreadable(nightly),
                    None,
                    Some(key),
                    Some(detail),
                    Some(notice),
                    false,
                );
            }
        };
        let parsed = crate::bounded_json::from_slice::<Value>(&bytes)
            .ok()
            .filter(Self::is_supported_schema);
        if let Some(data) = parsed {
            return Self::from_state(profile, path, data, Some(bytes), None, None, None, true);
        }
        // Corrupt or newer-version file: keep a copy aside, write writable defaults, and tell
        // the user at startup (W24; D29 keeps Next's profile separate from Electron's).
        // The defaults replace the file in one step. Were it missing for a moment, a crash
        // would make the next start a first start, with everything on that the user refused.
        let quarantined = aside(file);
        match fsio::write_atomic(&quarantined, &bytes) {
            Ok(()) => {
                let data = unreadable(nightly);
                let default_bytes = serde_json::to_vec_pretty(&data).expect("settings object");
                let mut written = write(file, Some(&bytes), &default_bytes);
                if written.is_err() {
                    match read(file) {
                        Ok(None) => written = write(file, None, &default_bytes),
                        // Another program, such as a sync tool, has put other settings there.
                        Ok(Some(now)) if now != bytes && now != default_bytes => {
                            return Self::load_profile(profile.as_deref(), nightly);
                        }
                        _ => {}
                    }
                }
                let (saved, error, error_detail) = match written {
                    Ok(()) => (Some(default_bytes), None, None),
                    Err(error) => {
                        let detail = format!("{}: {}", file.display(), error.into_io());
                        crate::app_log::error(&format!("cannot write default settings: {detail}"));
                        // The damaged file may still be there. Its copy is safe, so a later save
                        // replaces it, but no file from another program.
                        let current = read(file).ok().flatten();
                        let current = current.filter(|now| *now == bytes || *now == default_bytes);
                        (current, Some("errors.settings.save"), Some(detail))
                    }
                };
                Self::from_state(
                    profile,
                    path,
                    data,
                    saved,
                    error,
                    error_detail,
                    Some(StartupNotice::Recovered(Some(quarantined))),
                    true,
                )
            }
            Err(error) => {
                let detail = format!("{}: {error}", file.display());
                crate::app_log::error(&format!("cannot quarantine corrupt settings: {detail}"));
                Self::from_state(
                    profile,
                    path,
                    unreadable(nightly),
                    Some(bytes),
                    Some("errors.settings.load"),
                    Some(detail),
                    Some(StartupNotice::Recovered(None)),
                    false,
                )
            }
        }
    }

    /// Re-runs `Settings::load` against the profile directory used at startup,
    /// replacing the global `Settings` and notifying observers and windows.
    pub fn reload(cx: &mut App) {
        let store = cx.global::<Self>();
        if store.saving || store.path.is_none() {
            return;
        }
        let mut reloaded = Self::load_profile(store.profile.as_deref(), store.native_nightly());
        if store.pending && reloaded.error.is_none() && reloaded.saved == store.saved {
            Self::flush(cx);
            return;
        }
        if !reloaded.writable && (store.pending || store.deferred.is_some()) {
            reloaded.saved = store.saved.clone();
            reloaded.deferred = Some(store.deferred.as_ref().unwrap_or(&store.data).clone());
            reloaded.active = Preferences {
                usage_count: false,
                error_reports: Consent::Denied,
                agent_mcp: false,
                ..store.active.clone()
            };
        } else if reloaded.error.is_none()
            && reloaded.saved == store.saved
            && let Some(data) = &store.deferred
        {
            reloaded.data = data.clone();
            reloaded.active = Preferences::from_json(data);
            reloaded.pending = true;
        }
        let replaying = reloaded.pending;
        // An outside edit belongs to its writer. Reapply only outstanding refusals.
        let refused = store.refused;
        if store.refusal_unsaved() {
            reloaded.pending = reloaded.writable;
        }
        let shown = &store.active;
        let prev_language = shown.strings.language;
        reloaded.active.follows_display = shown.follows_display;
        reloaded.active.display_scale = shown.display_scale.clone();
        reloaded.usage_consent = cx.global::<Self>().usage_consent.clone();
        let ok = reloaded.error.is_none();
        let language_changed = reloaded.active.strings.language != prev_language;
        for waiter in cx.global_mut::<Self>().waiters.drain(..) {
            let _ = waiter.send(ok);
        }
        reloaded.keep_refused(refused);
        let usage = reloaded.active.usage_count;
        reloaded.usage_consent.store(usage, Ordering::Relaxed);
        let previous = super::update::nightly_choice(cx);
        // Even matching bytes can be awaiting directory sync. Only flush confirms a grant.
        if !replaying || reloaded.active.error_reports != Consent::Granted {
            crash_report::obey(reloaded.active.error_reports);
        }
        cx.set_global(reloaded);
        if ok && previous != super::update::nightly_choice(cx) {
            super::update::choice_changed(cx);
        }
        Self::flush(cx);
        if language_changed {
            super::menus(cx);
        }
        cx.refresh_windows();
    }

    pub fn refusal_unsaved(&self) -> bool {
        let refused = self.refused;
        self.path.is_some() && (refused.usage_count || refused.error_reports || refused.agent_mcp)
    }

    /// A refusal that could not be saved still holds, whatever the file says, and is written again.
    /// A file that cannot be read allows nothing, so there the refusal waits.
    fn keep_refused(&mut self, refused: Privacy) {
        self.refused = refused;
        if !self.writable {
            return;
        }
        let usage_count = refused.usage_count && self.active.usage_count;
        let error_reports = refused.error_reports && self.active.error_reports != Consent::Denied;
        let agent_mcp = refused.agent_mcp && self.active.agent_mcp;
        if !usage_count && !error_reports && !agent_mcp {
            return;
        }
        Preferences::migrate(&mut self.data);
        if usage_count {
            self.active.usage_count = false;
            self.data["usageCountEnabled"] = false.into();
        }
        if error_reports {
            self.active.error_reports = Consent::Denied;
            self.data["clientDiagnosticsPreference"] = Consent::Denied.as_str().into();
        }
        if agent_mcp {
            self.active.agent_mcp = false;
            consent::record(&mut self.data, false);
        }
        self.pending = true;
    }

    /// `scale` is for this window from here on. Nothing needs to be drawn again for it: a window whose
    /// own display scale changes is redrawn by GPUI.
    pub fn follow_display(window: &gpui::Window, cx: &App) {
        let active = &cx.global::<Self>().active;
        active.display_scale.set(window.scale_factor());
    }

    #[allow(clippy::too_many_arguments)]
    fn from_state(
        profile: Option<PathBuf>,
        path: Option<PathBuf>,
        data: Value,
        saved: Option<Vec<u8>>,
        error: Option<&'static str>,
        error_detail: Option<String>,
        startup_notice: Option<StartupNotice>,
        writable: bool,
    ) -> Self {
        let active = Preferences::from_json(&data);
        Self {
            installed_mcp: active.agent_mcp,
            usage_consent: Arc::new(AtomicBool::new(active.usage_count)),
            active,
            profile,
            path,
            data,
            error,
            error_detail,
            startup_notice,
            saved,
            writable,
            saving: false,
            pending: false,
            deferred: None,
            refused: Privacy::default(),
            pending_placement: None,
            proposed: None,
            waiters: Vec::new(),
        }
    }

    /// Consumes and formats the startup notice from loading `settings.json`, if any (W24).
    pub fn take_startup_notice(cx: &mut App) -> Option<String> {
        let store = cx.global_mut::<Self>();
        let notice = store.startup_notice.take()?;
        let strings = &store.active.strings;
        Some(match notice {
            StartupNotice::Recovered(Some(path)) => strings
                .text("errors.settings.recoveredWithPath")
                .replace("{path}", &format!("\u{2068}{}\u{2069}", path.display())),
            StartupNotice::Recovered(None) => strings.text("errors.settings.recovered").to_owned(),
            StartupNotice::StorageUnavailable => strings
                .text("errors.settings.storageUnavailable")
                .to_owned(),
            StartupNotice::FileUnusable => strings.text("errors.settings.fileUnusable").to_owned(),
        })
    }

    /// Resolves once every pending settings edit (including edits queued while an earlier flush is
    /// in flight) has settled on disk (W26).
    pub fn drain(cx: &mut App) -> oneshot::Receiver<bool> {
        let (tx, rx) = oneshot::channel();
        if !cx.has_global::<Self>() {
            let _ = tx.send(true);
            return rx;
        }
        Self::flush_placement(cx);
        Self::flush(cx);
        let store = cx.global_mut::<Self>();
        if !store.saving && !store.pending && store.proposed.is_none() {
            let _ = tx.send(store.path.is_some() && store.error.is_none());
        } else {
            store.waiters.push(tx);
        }
        rx
    }

    /// The author name stamped on new annotations (`authorName`, defaulting to the OS user; W25).
    pub fn author_name(cx: &App) -> Option<String> {
        let name = cx.try_global::<Self>()?.active.author_name.trim();
        (!name.is_empty()).then(|| name.to_owned())
    }

    pub fn skipped(&self, tag: &ReleaseTag) -> bool {
        self.skipped_version() == Some(tag.version())
    }

    pub fn skipped_version(&self) -> Option<&str> {
        self.data["skippedUpdateVersion"]
            .as_str()
            .map(evb_updater::health::normalize_version)
    }

    pub fn native_nightly(&self) -> Option<bool> {
        match self.data["updateChannel"].as_str()? {
            "nightly" => Some(true),
            "stable" => Some(false),
            _ => None,
        }
    }

    pub fn cohort(&self) -> Option<&str> {
        self.data["nativeUpdateCohort"].as_str()
    }

    pub fn remember_cohort(cookie: &str, cx: &mut App) {
        let store = cx.global_mut::<Self>();
        if !store.writable || store.path.is_none() || store.cohort() == Some(cookie) {
            return;
        }
        Preferences::migrate(&mut store.data);
        store.data["nativeUpdateCohort"] = cookie.into();
        store.pending = true;
        Self::flush(cx);
    }

    /// Registration failed. Only an installed grant needs a durable withdrawal.
    pub fn rollback_agent_mcp(cx: &mut App) {
        if cx.global::<Self>().active.agent_mcp {
            Self::set_agent_mcp(false, cx);
            let store = cx.global_mut::<Self>();
            store.refused.agent_mcp = store.installed_mcp;
        }
    }

    /// M23: saves whether External MCP is on. Only `assistant::runtime` calls it: with `true` after
    /// the user's yes, never while the question is open.
    pub fn set_agent_mcp(enabled: bool, cx: &mut App) {
        let store = cx.global_mut::<Self>();
        if store.active.agent_mcp == enabled {
            return;
        }
        store.active.agent_mcp = enabled;
        store.refused.agent_mcp = !enabled;
        if store.writable && store.path.is_some() {
            Preferences::migrate(&mut store.data);
            consent::record(&mut store.data, enabled);
            store.pending = true;
        } else if !store.writable {
            // It holds for this session.
            let key = store.error.unwrap_or("errors.settings.save");
            let notice = store.active.strings.text(key).to_owned();
            crate::workspace::session::add_notice(notice, cx);
        }
        Self::flush(cx);
        cx.refresh_windows();
    }

    /// Whether a save of a protected PDF does not ask first (M18). `copy`: it writes another file and
    /// leaves the protected one alone.
    pub fn suppresses_unencrypted_notice(&self, copy: bool) -> bool {
        let silenced = self.active.unprotected_silenced;
        silenced.original || copy && silenced.copy
    }

    /// The reader asked not to see the unencrypted-save notice again, for a `copy` only if that is what
    /// they saved. A settings file that cannot be written keeps it on, as `unencryptedSaveNoticeGate`
    /// does.
    pub fn suppress_unencrypted_notice(copy: bool, cx: &mut App) {
        let store = cx.global_mut::<Self>();
        if !store.writable || store.path.is_none() || store.suppresses_unencrypted_notice(copy) {
            return;
        }
        Preferences::migrate(&mut store.data);
        store.silence_unprotected(Silenced {
            original: !copy,
            copy: copy || store.active.unprotected_silenced.copy,
        });
        store.pending = true;
        Self::flush(cx);
    }

    fn silence_unprotected(&mut self, silenced: Silenced) {
        self.active.unprotected_silenced = silenced;
        unprotected_notice::write(&mut self.data, silenced, consent::is_next());
    }

    /// The languages of an OCR that started: the next file starts with them.
    pub fn remember_ocr_languages(languages: &[&'static str], cx: &mut App) {
        let store = cx.global_mut::<Self>();
        if store.active.ocr_languages == languages {
            return;
        }
        store.active.ocr_languages = languages.to_vec();
        if let Some(data) = &mut store.deferred {
            data["lastOcrLanguages"] = languages.into();
        }
        if !store.writable {
            return;
        }
        Preferences::migrate(&mut store.data);
        store.data["lastOcrLanguages"] = languages.into();
        store.pending = true;
        Self::flush(cx);
    }

    /// Updates a single preference key in `settings.json` and refreshes `active` (C8 storage PR,
    /// handoff 4 for Tracks A, B, C and C8 Settings page). Leaves foreign keys untouched.
    #[allow(
        dead_code,
        reason = "C8 storage handoff for Tracks A, B, C and C8 Settings page"
    )]
    pub fn set_preference(edit: PreferenceEdit, cx: &mut App) {
        let store = cx.global_mut::<Self>();
        if !store.writable {
            let key = store.error.unwrap_or("errors.settings.save");
            store.error = Some(key);
            let notice = store.active.strings.text(key).to_owned();
            crate::workspace::session::add_notice(notice, cx);
            cx.refresh_windows();
            return;
        }
        let mut rebuild_menus = false;
        Preferences::migrate(&mut store.data);
        match edit {
            PreferenceEdit::Locale(index) => {
                let index = index % LANGUAGES.len();
                store.active.strings = Strings::new(index);
                store.data["locale"] = LANGUAGES[index].0.into();
                rebuild_menus = true;
            }
            PreferenceEdit::Dark(dark) => {
                store.active.dark = dark;
                store.data["theme"] = if dark { "dark" } else { "light" }.into();
            }
            PreferenceEdit::UiScale(index) => {
                let index = index % SCALES.len();
                store.active.scale = index;
                store.data["uiScale"] = SCALES[index].0.into();
            }
            PreferenceEdit::DefaultZoomPreset(index) => {
                let index = index % ZOOMS.len();
                store.active.zoom = index;
                store.data["defaultZoomPreset"] = ZOOMS[index].into();
            }
            PreferenceEdit::DefaultViewMode(mode) => {
                store.active.default_view_mode = mode;
                store.data["defaultViewMode"] = mode.as_str().into();
            }
            PreferenceEdit::DefaultContinuousScroll(continuous) => {
                store.active.continuous = continuous;
                store.data["defaultContinuousScroll"] = continuous.into();
            }
            PreferenceEdit::RememberDocumentView(remember) => {
                store.active.remember_view = remember;
                store.data["reopenWhereLeft"] = remember.into();
            }
            PreferenceEdit::EqualizePageWidths(equalize) => {
                store.active.equalize_page_widths = equalize;
                store.data["equalizePageWidths"] = equalize.into();
            }
            PreferenceEdit::DefaultAnnotationColor(color) => {
                let normalized = normalize_annotation_color(&color);
                store.active.default_annotation_color = normalized.clone();
                store.data["defaultAnnotationColor"] = normalized.into();
                // The tools that start from the default take the new one.
                let styles = &mut store.active.annotation_styles;
                if styles.forget_inherited_colors() {
                    store.data["annotationStyles"] = styles.to_json();
                }
            }
            PreferenceEdit::AnnotationStyles(styles) => {
                let normalized = styles.normalized();
                store.data["annotationStyles"] = normalized.to_json();
                store.active.annotation_styles = normalized;
            }
            PreferenceEdit::RememberAnnotationColor(color) => {
                let Some(hex) = normalize_hex_color_opt(&color) else {
                    return;
                };
                let recent = normalize_recent_annotation_colors(
                    std::iter::once(hex).chain(store.active.recent_annotation_colors.clone()),
                );
                store.data["recentAnnotationColors"] = Value::Array(
                    recent
                        .iter()
                        .map(|item| Value::String(item.clone()))
                        .collect(),
                );
                store.active.recent_annotation_colors = recent;
            }
            PreferenceEdit::AuthorName(name) => {
                let trimmed: String = name.trim().chars().take(MAX_AUTHOR_NAME_LENGTH).collect();
                store.data["authorName"] = trimmed.clone().into();
                store.active.author_name = if trimmed.is_empty() {
                    os_username()
                } else {
                    trimmed
                };
            }
            PreferenceEdit::SystemTitleBar(enabled) => {
                store.active.system_title_bar = enabled;
                store.data["systemTitleBar"] = enabled.into();
            }
            PreferenceEdit::TabMemoryPolicy(policy) => {
                store.active.tab_memory_policy = policy;
                store.data["tabMemoryPolicy"] = policy.as_str().into();
            }
            PreferenceEdit::PerformanceMode(mode) => {
                store.active.performance_mode = mode;
                store.data["performanceMode"] = mode.as_str().into();
            }
            PreferenceEdit::OptimizePdfOnSaveAs(enabled) => {
                store.active.optimize_pdf_on_save_as = enabled;
                store.data["optimizePdfOnSaveAs"] = enabled.into();
            }
            PreferenceEdit::AssistantPanelEnabled(enabled) => {
                store.active.assistant = enabled;
                store.data["assistantPanelEnabled"] = enabled.into();
            }
            PreferenceEdit::SuppressUnencryptedSaveNotice(suppress) => {
                // The switch speaks for every save, so an answer for copies alone ends here.
                store.silence_unprotected(Silenced {
                    original: suppress,
                    copy: false,
                });
            }
            PreferenceEdit::UsageCount(enabled) => {
                store.active.usage_count = enabled;
                store.refused.usage_count = !enabled;
                store.usage_consent.store(enabled, Ordering::Relaxed);
                store.data["usageCountEnabled"] = enabled.into();
            }
            PreferenceEdit::ErrorReports(consent) => {
                store.active.error_reports = consent;
                store.refused.error_reports = consent == Consent::Denied;
                store.data["clientDiagnosticsPreference"] = consent.as_str().into();
                // `flush` allows sending when the consent is on disk.
                if consent != Consent::Granted {
                    crash_report::obey(consent);
                }
            }
            PreferenceEdit::SuppressDefaultViewerPrompt(suppress) => {
                store.active.suppress_default_viewer_prompt = suppress;
                store.data["suppressDefaultViewerPrompt"] = suppress.into();
            }
            PreferenceEdit::DefaultViewerPrompt(state, suppress) => {
                store.active.suppress_default_viewer_prompt = suppress;
                store.data["suppressDefaultViewerPrompt"] = suppress.into();
                store.data["defaultViewerPrompt"] = state.to_json();
                store.active.default_viewer_prompt = state;
            }
            PreferenceEdit::PenTabletMode(enabled) => {
                store.active.pen_tablet_mode = enabled;
                store.data["penTabletMode"] = enabled.into();
            }
            PreferenceEdit::AnnotationKeepActive(enabled) => {
                store.active.annotation_keep_active = enabled;
                store.data["annotationKeepActive"] = enabled.into();
            }
            PreferenceEdit::SidebarWidth(width) => {
                let clamped = clamp_panel_width(
                    Some(width),
                    SIDEBAR_WIDTH_MIN,
                    SIDEBAR_WIDTH_MAX,
                    SIDEBAR_WIDTH_DEFAULT,
                );
                store.active.sidebar_width = clamped;
                store.data["sidebarWidth"] = clamped.into();
            }
            PreferenceEdit::AssistantWidth(width) => {
                let clamped = clamp_panel_width(
                    Some(width),
                    ASSISTANT_WIDTH_MIN,
                    ASSISTANT_WIDTH_MAX,
                    ASSISTANT_WIDTH_DEFAULT,
                );
                store.active.assistant_width = clamped;
                store.data["assistantWidth"] = clamped.into();
            }
        }
        store.pending = true;
        Self::flush(cx);
        if rebuild_menus {
            super::menus(cx);
        }
        cx.refresh_windows();
    }

    /// Convenience wrapper for persisting `annotationStyles` through the one `Settings` writer.
    #[allow(dead_code, reason = "C8 storage handoff for Track A (A4 ED-06/ED-39)")]
    pub fn set_annotation_styles(styles: AnnotationStyles, cx: &mut App) {
        Self::set_preference(PreferenceEdit::AnnotationStyles(Box::new(styles)), cx);
    }

    /// Remembers `color` at the front of the colour picker's "Used lately" row.
    pub fn remember_annotation_color(color: &str, cx: &mut App) {
        if normalize_hex_color_opt(color).is_some() {
            Self::set_preference(
                PreferenceEdit::RememberAnnotationColor(color.to_owned()),
                cx,
            );
        }
    }

    /// The stored object, for readers of fields this projection does not own.
    pub fn raw(&self) -> &Value {
        &self.data
    }

    /// Whether usage may be counted, as it is when read.
    pub fn usage_consent(&self) -> Arc<AtomicBool> {
        self.usage_consent.clone()
    }

    /// M23: the UTC periods of an accepted usage count, as `persistPeriods` writes them.
    pub fn record_usage((day, week, month): (String, String, String), cx: &mut App) {
        let store = cx.global_mut::<Self>();
        if !store.writable || store.path.is_none() {
            return;
        }
        Preferences::migrate(&mut store.data);
        store.data["usageCountLastSentDay"] = day.into();
        store.data["usageCountLastSentWeek"] = week.into();
        store.data["usageCountLastSentMonth"] = month.into();
        store.pending = true;
        Self::flush(cx);
    }

    /// Whether no write is under way. What a failed write left has been reported, and would
    /// otherwise keep an app with a broken settings file from ever being updated.
    pub fn settled(&self) -> bool {
        !self.saving && self.proposed.is_none()
    }

    pub fn can_persist(&self) -> bool {
        self.writable && self.path.is_some()
    }

    /// A skip is effective only after its snapshot commits.
    /// The writer still accepts and coalesces unrelated edits meanwhile.
    pub fn save_update(edit: UpdateEdit, cx: &mut App) -> Option<oneshot::Receiver<bool>> {
        let store = cx.global_mut::<Self>();
        if !store.writable || store.path.is_none() || store.proposed.is_some() {
            return None;
        }
        let (done, result) = oneshot::channel();
        store.proposed = Some(Proposed { edit, done });
        Self::flush(cx);
        Some(result)
    }

    #[cfg(test)]
    pub fn change(row: usize, delta: isize, cx: &mut App) {
        let store = cx.global_mut::<Self>();
        if !store.writable || row >= LABELS.len() - 1 {
            return;
        }
        store.active.change(row, delta);
        store.active.patch(&mut store.data, row);
        store.pending = true;
        Self::flush(cx);
        if row == 0 {
            super::menus(cx);
        }
        cx.refresh_windows();
    }

    pub fn placement(&self) -> Option<super::placement::Placement> {
        self.pending_placement
            .clone()
            .or_else(|| super::placement::Placement::decode(&self.data["nativeWindowPlacement"]))
    }

    pub fn remember_placement(placement: &super::placement::Placement, cx: &mut App) {
        let store = cx.global_mut::<Self>();
        if !store.can_persist() || store.placement().as_ref() == Some(placement) {
            return;
        }
        // A previous write finishing during a drag must not trigger a write per step.
        let schedule = store.pending_placement.replace(placement.clone()).is_none();
        if !store.waiters.is_empty() {
            // Include a resize during the final write in the drain's follow-up.
            Self::flush_placement(cx);
        } else if schedule {
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(400))
                    .await;
                cx.update(|cx| {
                    Self::flush_placement(cx);
                    Self::flush(cx);
                });
            })
            .detach();
        }
    }

    fn flush_placement(cx: &mut App) {
        let store = cx.global_mut::<Self>();
        if let Some(placement) = store.pending_placement.take() {
            store.data["nativeWindowPlacement"] = serde_json::json!(placement);
            store.pending = true;
        }
    }

    pub fn flush(cx: &mut App) {
        let store = cx.global_mut::<Self>();
        if store.saving || (!store.pending && store.proposed.is_none()) {
            return;
        }
        let Some(path) = store.path.clone() else {
            store.pending = false;
            return;
        };
        let proposal = store.proposed.take();
        let mut snapshot = store.data.clone();
        if let Some(proposal) = &proposal {
            proposal.edit.apply(&mut snapshot);
        }
        let granted = Consent::from_settings(&snapshot) == Consent::Granted;
        let bytes = serde_json::to_vec_pretty(&snapshot).expect("settings object");
        let before = store.saved.clone();
        store.saving = true;
        let edited = std::mem::take(&mut store.pending);
        let task = cx.background_executor().spawn(async move {
            let result = write(&path, before.as_deref(), &bytes);
            (result, bytes)
        });
        cx.spawn(async move |cx| {
            let (result, bytes) = task.await;
            cx.update(|cx| {
                let store = cx.global_mut::<Self>();
                store.saving = false;
                if !matches!(result, Err(fsio::AtomicWriteError::BeforeReplace(_))) {
                    store.installed_mcp = consent::given(&snapshot);
                    store.refused.agent_mcp |= store.installed_mcp && !store.active.agent_mcp;
                    store.saved = Some(bytes);
                }
                match result {
                    Ok(()) => {
                        // A later refusal may have arrived during a grant's flush.
                        store.refused.usage_count &=
                            crate::assistant::usage::State::from_settings(&snapshot).enabled;
                        store.refused.error_reports &=
                            Consent::from_settings(&snapshot) != Consent::Denied;
                        store.refused.agent_mcp &= store.installed_mcp;
                        store.error = None;
                        store.error_detail = None;
                        // The user may have refused while this was written.
                        if granted && store.active.error_reports == Consent::Granted {
                            crash_report::obey(Consent::Granted);
                        }
                        if let Some(proposal) = proposal {
                            proposal.edit.apply(&mut store.data);
                            let _ = proposal.done.send(true);
                        }
                        Self::flush(cx);
                        let store = cx.global_mut::<Self>();
                        if !store.saving && !store.pending && store.proposed.is_none() {
                            for waiter in store.waiters.drain(..) {
                                let _ = waiter.send(true);
                            }
                        }
                    }
                    Err(error) => {
                        let error = error.into_io();
                        let detail = error.to_string();
                        crate::app_log::error(&format!("cannot save settings: {detail}"));
                        store.pending |= edited;
                        // A failed preference must not leak into a later
                        // unrelated write. Also release any queued waiter.
                        for proposal in proposal.into_iter().chain(store.proposed.take()) {
                            let _ = proposal.done.send(false);
                        }
                        store.error = Some("errors.settings.save");
                        store.error_detail = Some(detail.clone());
                        let notice = store.active.strings.text("errors.settings.save").to_owned();
                        for waiter in store.waiters.drain(..) {
                            let _ = waiter.send(false);
                        }
                        // W24: keep save failures visible in the window even after Settings closes.
                        crate::workspace::session::add_error_notice(notice, Some(detail), cx);
                    }
                }
                cx.refresh_windows();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn settings_retry_keeps_the_author_through_an_unreadable_reload(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let original = r#"{"authorName":"Ada","usageCountEnabled":true}"#;
        fs::write(&file, original).unwrap();
        cx.update(|cx| cx.set_global(Settings::load(Some(dir.path()))));
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        cx.update(|cx| Settings::set_preference(PreferenceEdit::AuthorName("Bea".into()), cx));
        cx.run_until_parked();
        assert!(cx.read(|cx| cx.global::<Settings>().error.is_some()));

        cx.update(Settings::reload);
        cx.read(|cx| {
            let store = cx.global::<Settings>();
            assert_eq!(store.error, Some("errors.settings.fileUnusable"));
            assert!(!store.active.usage_count);
            assert_eq!(store.active.error_reports, Consent::Denied);
            assert!(!crate::assistant::usage::State::from_settings(store.raw()).enabled);
            assert_eq!(store.active.author_name, "Bea");
        });
        cx.update(Settings::reload);
        fs::remove_dir(&file).unwrap();
        fs::write(&file, original).unwrap();
        cx.update(Settings::reload);
        cx.run_until_parked();
        let saved = Settings::load(Some(dir.path()));
        assert_eq!(saved.active.author_name, "Bea");
        assert!(saved.active.usage_count);
    }

    #[gpui::test]
    fn settings_retry_when_the_profile_directory_returns(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        let away = dir.path().join("away");
        fs::create_dir(&profile).unwrap();
        fs::write(profile.join("settings.json"), r#"{"authorName":"Ada"}"#).unwrap();
        cx.update(|cx| cx.set_global(Settings::load(Some(&profile))));
        fs::rename(&profile, &away).unwrap();
        cx.update(|cx| Settings::set_preference(PreferenceEdit::AuthorName("Bea".into()), cx));
        cx.run_until_parked();
        cx.update(Settings::reload);
        assert!(cx.read(|cx| cx.global::<Settings>().error.is_some()));
        fs::rename(&away, &profile).unwrap();
        cx.update(Settings::reload);
        cx.run_until_parked();
        assert_eq!(Settings::load(Some(&profile)).active.author_name, "Bea");
    }

    #[gpui::test]
    fn settings_retry_waits_for_a_deferred_grant_to_commit(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let denied = r#"{"clientDiagnosticsPreference":"denied"}"#;
        fs::write(&file, denied).unwrap();
        cx.update(|cx| cx.set_global(Settings::load(Some(dir.path()))));
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        cx.update(|cx| {
            Settings::set_preference(PreferenceEdit::ErrorReports(Consent::Granted), cx)
        });
        cx.run_until_parked();
        cx.update(Settings::reload);
        fs::remove_dir(&file).unwrap();
        fs::write(&file, denied).unwrap();
        cx.update(|cx| {
            Settings::reload(cx);
            assert_eq!(crash_report::OBEYED.get(), Consent::Denied);
        });
        cx.run_until_parked();
        assert_eq!(crash_report::OBEYED.get(), Consent::Granted);
    }

    #[gpui::test]
    fn settings_retry_does_not_trust_a_grant_after_directory_sync_failed(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::store::drill::testing;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let away = dir.path().join("away");
        fs::write(&file, r#"{"clientDiagnosticsPreference":"denied"}"#).unwrap();
        crash_report::OBEYED.set(Consent::Denied);
        testing::on("atomic-directory-sync", || {
            Err(io::ErrorKind::StorageFull.into())
        });
        cx.update(|cx| {
            cx.set_global(Settings::load(Some(dir.path())));
            Settings::set_preference(PreferenceEdit::ErrorReports(Consent::Granted), cx);
        });
        cx.run_until_parked();
        testing::clear();
        assert!(cx.read(|cx| cx.global::<Settings>().error.is_some()));
        assert_eq!(
            Settings::load(Some(dir.path())).active.error_reports,
            Consent::Granted
        );
        assert_eq!(crash_report::OBEYED.get(), Consent::Denied);
        fs::rename(&file, &away).unwrap();
        fs::create_dir(&file).unwrap();
        cx.update(Settings::reload);
        fs::remove_dir(&file).unwrap();
        fs::rename(&away, &file).unwrap();
        cx.update(|cx| {
            Settings::reload(cx);
            assert_eq!(crash_report::OBEYED.get(), Consent::Denied);
        });
        cx.run_until_parked();
        assert_eq!(crash_report::OBEYED.get(), Consent::Granted);
    }

    #[cfg(unix)]
    #[test]
    fn settings_retry_accepts_a_profile_without_listing_permission() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path();
        fs::set_permissions(profile, fs::Permissions::from_mode(0o300)).unwrap();
        let loaded = Settings::load(Some(profile));
        fs::set_permissions(profile, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(loaded.writable);
        assert_eq!(loaded.error, None);
    }

    #[gpui::test]
    fn settings_retry_keeps_the_latest_ocr_languages(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        cx.update(|cx| cx.set_global(Settings::load(Some(dir.path()))));
        fs::create_dir(&file).unwrap();
        cx.update(|cx| Settings::remember_ocr_languages(&["eng"], cx));
        cx.run_until_parked();
        cx.update(Settings::reload);
        cx.update(|cx| Settings::remember_ocr_languages(&["rus"], cx));
        fs::remove_dir(&file).unwrap();
        cx.update(Settings::reload);
        cx.run_until_parked();
        assert_eq!(
            Settings::load(Some(dir.path())).active.ocr_languages,
            ["rus"]
        );
    }

    #[gpui::test]
    fn settings_retry_without_a_profile_never_waits_for_a_writer(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            Settings::set_preference(PreferenceEdit::Dark(true), cx);
            let mut drained = Settings::drain(cx);
            Settings::reload(cx);
            assert_eq!(drained.try_recv().unwrap(), Some(false));
            assert!(!cx.global::<Settings>().pending);
        });
    }

    #[gpui::test]
    fn settings_retry_can_replace_a_file_that_will_not_sync(cx: &mut gpui::TestAppContext) {
        use crate::store::drill::testing;
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("settings.json"),
            r#"{"usageCountEnabled":true}"#,
        )
        .unwrap();
        testing::on("atomic-directory-sync", || {
            Err(io::ErrorKind::StorageFull.into())
        });
        cx.update(|cx| {
            cx.set_global(Settings::load(Some(dir.path())));
            Settings::set_preference(PreferenceEdit::UsageCount(false), cx);
        });
        cx.run_until_parked();
        testing::clear();
        assert!(cx.read(|cx| cx.global::<Settings>().refusal_unsaved()));
        let mut fail = true;
        testing::on("full-sync", move || {
            if std::mem::take(&mut fail) {
                Err(io::ErrorKind::PermissionDenied.into())
            } else {
                Ok(())
            }
        });
        let mut retry = cx.update(Settings::drain);
        cx.run_until_parked();
        testing::clear();
        assert_eq!(retry.try_recv().unwrap(), Some(true));
        assert!(!cx.read(|cx| cx.global::<Settings>().refusal_unsaved()));
        assert!(!Settings::load(Some(dir.path())).active.usage_count);
    }

    #[gpui::test]
    fn settings_retry_a_theme_edit_does_not_refuse_another_instances_usage_choice(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("settings.json"),
            r#"{"usageCountEnabled":false}"#,
        )
        .unwrap();
        let first = Settings::load(Some(dir.path()));
        cx.update(|cx| {
            cx.set_global(Settings::load(Some(dir.path())));
            Settings::set_preference(PreferenceEdit::UsageCount(true), cx);
        });
        cx.run_until_parked();
        assert!(Settings::load(Some(dir.path())).active.usage_count);
        cx.update(|cx| {
            cx.set_global(first);
            Settings::set_preference(PreferenceEdit::Dark(true), cx);
        });
        cx.run_until_parked();
        assert!(cx.read(|cx| cx.global::<Settings>().error.is_some()));
        assert!(!cx.read(|cx| cx.global::<Settings>().refusal_unsaved()));
        cx.update(Settings::reload);
        cx.run_until_parked();
        assert!(cx.read(|cx| cx.global::<Settings>().active.usage_count));
        assert!(Settings::load(Some(dir.path())).active.usage_count);
    }

    #[gpui::test]
    fn settings_retry_includes_edits_queued_during_the_failed_flush(cx: &mut gpui::TestAppContext) {
        use crate::store::drill::testing;
        let dir = tempfile::tempdir().unwrap();
        testing::on("atomic-directory-sync", || {
            Err(io::ErrorKind::StorageFull.into())
        });
        let mut first = cx.update(|cx| {
            cx.set_global(Settings::load(Some(dir.path())));
            Settings::change(1, 1, cx);
            Settings::change(3, 1, cx);
            Settings::drain(cx)
        });
        cx.run_until_parked();
        testing::clear();
        assert_eq!(first.try_recv().unwrap(), Some(false));
        cx.update(Settings::reload);
        let mut retry = cx.update(Settings::drain);
        cx.run_until_parked();
        assert_eq!(retry.try_recv().unwrap(), Some(true));
        let reloaded = Settings::load(Some(dir.path()));
        assert!(reloaded.active.dark);
        assert_eq!(reloaded.data["defaultZoomPreset"], "fit-height");
    }

    #[gpui::test]
    fn settings_retry_holds_refusals_until_the_folder_syncs(cx: &mut gpui::TestAppContext) {
        use crate::store::drill::testing;
        for choice in ["reports", "usage", "mcp"] {
            for external in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let file = dir.path().join("settings.json");
                fs::write(
                    &file,
                    r#"{"clientDiagnosticsPreference":"denied","usageCountEnabled":false}"#,
                )
                .unwrap();
                let set = |yes, cx: &mut App| match choice {
                    "reports" => Settings::set_preference(
                        PreferenceEdit::ErrorReports(if yes {
                            Consent::Granted
                        } else {
                            Consent::Denied
                        }),
                        cx,
                    ),
                    "usage" => Settings::set_preference(PreferenceEdit::UsageCount(yes), cx),
                    _ => Settings::set_agent_mcp(yes, cx),
                };
                testing::on("atomic-directory-sync", || {
                    Err(io::ErrorKind::StorageFull.into())
                });
                cx.update(|cx| {
                    cx.set_global(Settings::load(Some(dir.path())));
                    set(true, cx);
                    set(false, cx);
                });
                cx.run_until_parked();
                assert!(
                    cx.read(|cx| cx.global::<Settings>().refusal_unsaved()),
                    "{choice}"
                );
                if external {
                    let mut data: Value =
                        serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
                    data["theme"] = "dark".into();
                    fs::write(&file, data.to_string()).unwrap();
                    let mut drain = cx.update(Settings::drain);
                    cx.run_until_parked();
                    assert_eq!(drain.try_recv().unwrap(), Some(false));
                }
                cx.update(Settings::reload);
                cx.run_until_parked();
                assert!(
                    cx.read(|cx| cx.global::<Settings>().refusal_unsaved()),
                    "second failure: {choice}"
                );
                testing::clear();
                // There is still no space for a new temporary file.
                testing::on("manifest-temp-written", || {
                    Err(io::ErrorKind::StorageFull.into())
                });
                cx.update(Settings::reload);
                cx.run_until_parked();
                testing::clear();
                assert!(!cx.read(|cx| cx.global::<Settings>().refusal_unsaved()));
                let active = Settings::load(Some(dir.path())).active;
                assert!(!active.usage_count && !active.agent_mcp);
                assert_eq!(active.error_reports, Consent::Denied);
                assert_eq!(active.dark, external);
            }
        }
    }

    #[test]
    fn skipping_a_next_version_preserves_unrelated_settings() {
        let dir = crate::store::testing::scratch("update-channel");
        let file = dir.join("settings.json");
        let tag = ReleaseTag::parse_version("0.1.630-nightly.20261220.2").unwrap();
        let mut data = json!({"version":1, "locale":"pt-BR", "future":{"key":7},
            "nativeUpdateCohort":"1111-abcd-3456-7890"});
        UpdateEdit::Skip(tag.clone()).apply(&mut data);
        let bytes = serde_json::to_vec(&data).unwrap();
        write(&file, None, &bytes).unwrap();
        let before = Settings::load(Some(&dir));
        assert!(before.skipped(&tag));
        let newer = ReleaseTag::parse_version("0.1.630-nightly.20261220.3").unwrap();
        UpdateEdit::Skip(newer.clone()).apply(&mut data);
        let next = serde_json::to_vec(&data).unwrap();
        write(&file, Some(&bytes), &next).unwrap();
        let after = Settings::load(Some(&dir));
        assert!(after.skipped(&newer));
        assert!(!after.skipped(&tag));
        assert_eq!(after.data["future"]["key"], 7);
        assert_eq!(after.data["locale"], "pt-BR");
        assert_eq!(after.cohort(), before.cohort());
        assert_eq!(after.data["version"], VERSION);
        assert_eq!(after.data["tabMemoryPolicy"], "conservative");
        fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn skip_and_interleaved_edits_commit_in_order(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let mut done = cx.update(|cx| {
            cx.set_global(Settings::load(Some(dir.path())));
            Settings::change(1, 1, cx);
            let done = Settings::save_update(
                UpdateEdit::Skip(ReleaseTag::parse_version("0.1.632-nightly.20261220.2").unwrap()),
                cx,
            )
            .unwrap();
            Settings::change(3, 1, cx);
            Settings::remember_cohort("1111-abcd-3456-7890", cx);
            let store = cx.global::<Settings>();
            assert!(store.data["skippedUpdateVersion"].is_null());
            assert!(!store.settled());
            done
        });
        cx.run_until_parked();
        assert_eq!(done.try_recv().unwrap(), Some(true));
        cx.read(|cx| {
            let store = cx.global::<Settings>();
            assert!(store.settled());
            assert_eq!(
                store.data["skippedUpdateVersion"],
                "0.1.632-nightly.20261220.2"
            );
            assert_eq!(store.data, Settings::load(Some(dir.path())).data);
            assert_eq!(store.data["theme"], "dark");
            assert_eq!(store.data["defaultZoomPreset"], "fit-height");
            assert_eq!(store.cohort(), Some("1111-abcd-3456-7890"));
        });
    }

    #[gpui::test]
    fn a_failed_skip_commit_cannot_leak_into_a_different_edit(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let before = br#"{"version":2,"updateChannel":"stable","skippedUpdateVersion":"0.1.631"}"#;
        fs::write(&file, before).unwrap();
        let mut done = cx.update(|cx| {
            cx.set_global(Settings::load(Some(dir.path())));
            fs::write(&file, b"foreign write").unwrap();
            Settings::save_update(
                UpdateEdit::Skip(ReleaseTag::parse_version("0.1.632-nightly.20261220.2").unwrap()),
                cx,
            )
            .unwrap()
        });
        cx.run_until_parked();
        assert_eq!(done.try_recv().unwrap(), Some(false));
        assert_eq!(fs::read(&file).unwrap(), b"foreign write");
        fs::write(&file, before).unwrap();
        cx.update(|cx| Settings::change(1, 1, cx));
        cx.run_until_parked();
        let store = Settings::load(Some(dir.path()));
        assert_eq!(store.data["updateChannel"], "stable");
        assert_eq!(store.data["skippedUpdateVersion"], "0.1.631");
        assert!(store.active.dark);
    }

    #[test]
    fn migrating_one_preference_retains_the_other_clients_data() {
        let mut data = json!({"version":1,"theme":"dark","performanceMode":"high",
            "updateChannel":"nightly","defaultZoomPreset":"125","authorName":"س"});
        let mut settings = Preferences::from_json(&data);
        assert_eq!(settings.value(3), "125%");
        settings.change(3, -1);
        settings.patch(&mut data, 3);
        assert_eq!(
            data,
            json!({"version":2,"theme":"dark","performanceMode":"high",
            "tabMemoryPolicy":"conservative","updateChannel":"nightly",
            "defaultZoomPreset":"100","authorName":"س"})
        );
    }

    /// `updateSettings` of 0.1.637 cuts the author at 256 UTF-16 units, here within an emoji, and wrote this file.
    #[test]
    fn an_author_cut_within_an_emoji_does_not_cost_the_stable_settings() {
        let dir = crate::store::testing::scratch("settings-half-emoji");
        let written = include_str!("../../tests/fixtures/stable-0.1.637/settings.json.fixture");
        assert!(written.contains(r#"R\ud83d""#));
        fs::write(dir.join("settings.json"), written).unwrap();
        let settings = Settings::load(Some(&dir));
        assert!(settings.startup_notice.is_none());
        assert!(settings.active.dark);
        assert_eq!(settings.active.value(0), "Deutsch");
        assert_eq!(settings.active.error_reports, Consent::Denied);
        assert!(!settings.active.usage_count);
        assert!(written.contains(r#""rememberDocumentView": false"#));
        assert!(
            settings.active.remember_view,
            "Electron's false is no choice"
        );
        assert_eq!(
            settings.active.author_name,
            format!("{}\u{fffd}", "R".repeat(255))
        );
        fs::remove_dir_all(dir).unwrap();
    }

    /// `migrateSettings`: only a number above the known version is a newer file. The rest counts as the first.
    #[test]
    fn an_odd_version_does_not_cost_the_settings() {
        let dir = crate::store::testing::scratch("settings-odd-version");
        let file = dir.join("settings.json");
        for version in ["null", r#""2""#, "0", "-3", "1.5", "2.0", "[]"] {
            let text = format!(r#"{{"version":{version},"theme":"dark","locale":"de"}}"#);
            fs::write(&file, &text).unwrap();
            let settings = Settings::load(Some(&dir));
            assert!(settings.startup_notice.is_none(), "{version}");
            assert!(settings.active.dark, "{version}");
            assert_eq!(fs::read_to_string(&file).unwrap(), text);
        }
        fs::write(&file, r#"{"version":2.5,"theme":"dark"}"#).unwrap();
        assert!(!Settings::load(Some(&dir)).active.dark);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn changed_locale_preserves_foreign_keys_and_never_overwrites_a_newer_file() {
        let dir = crate::store::testing::scratch("shell-settings");
        let file = dir.join("settings.json");
        fs::write(
            &file,
            br#"{"version":2,"locale":"pt-BR","theme":"dark","x":{"n":9},"authorName":"A"}"#,
        )
        .unwrap();
        let mut store = Settings::load(Some(&dir));
        assert!(store.active.dark);
        assert_eq!(store.active.value(0), "Português (Brasil)");
        store.active.change(0, 1);
        store.active.patch(&mut store.data, 0);
        let bytes = serde_json::to_vec(&store.data).unwrap();
        write(&file, store.saved.as_deref(), &bytes).unwrap();
        let reloaded = Settings::load(Some(&dir));
        assert_eq!(reloaded.active.value(0), "Nederlands");
        assert_eq!(reloaded.data["x"]["n"], 9);
        assert_eq!(reloaded.data["authorName"], "A");
        for bad in [r#"{"version":99}"#, "[]", "broken"] {
            fs::write(&file, bad).unwrap();
            assert!(write(&file, Some(&bytes), &bytes).is_err());
            let recovered = Settings::load(Some(&dir));
            assert!(
                recovered.writable,
                "quarantined settings must start writable on defaults (W24)"
            );
            assert!(recovered.error.is_none());
            assert!(!recovered.active.usage_count, "no consent can be read");
            let again = Settings::load(Some(&dir));
            assert!(!again.active.usage_count, "the next start keeps it off");
            let Some(StartupNotice::Recovered(Some(quarantined))) = recovered.startup_notice else {
                panic!("expected quarantine startup notice for {bad}");
            };
            assert_eq!(fs::read_to_string(&quarantined).unwrap(), bad);
            assert_eq!(
                serde_json::from_slice::<Value>(&fs::read(&file).unwrap()).unwrap()["version"],
                VERSION
            );
            // The lost file may have held a refusal.
            assert_eq!(recovered.active.error_reports, Consent::Denied);
            assert_eq!(
                Settings::load(Some(&dir)).active.error_reports,
                Consent::Denied
            );
        }
        // Unreadable settings (e.g., directory at settings.json) are left untouched and reported.
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        let unreadable = Settings::load(Some(&dir));
        assert!(!unreadable.writable);
        assert!(!unreadable.active.usage_count, "no consent can be read");
        assert!(!crate::assistant::usage::State::from_settings(&unreadable.data).enabled);
        assert_eq!(unreadable.active.error_reports, Consent::Denied);
        assert_eq!(unreadable.error, Some("errors.settings.fileUnusable"));
        assert_eq!(unreadable.startup_notice, Some(StartupNotice::FileUnusable));
        assert!(file.is_dir());
        fs::remove_dir(&file).unwrap();
        assert_eq!(
            Settings::load(Some(&dir)).active.error_reports,
            Consent::Unknown,
            "a new profile is asked"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_interrupted_recovery_of_damaged_settings_never_turns_the_count_on() {
        use crate::store::drill::{Forced, testing as drill};
        for point in ["manifest-temp-written", "atomic-directory-sync"] {
            for write in 1..=2 {
                let dir = tempfile::tempdir().unwrap();
                let file = dir.path().join("settings.json");
                let damaged = br#"{"usageCountEnabled":false,"#;
                fs::write(&file, damaged).unwrap();
                let mut seen = 0;
                drill::on(point, move || {
                    seen += 1;
                    if seen == write {
                        return Err(io::Error::other(Forced));
                    }
                    Ok(())
                });
                let stopped = Settings::load(Some(dir.path()));
                drill::clear();
                assert!(!stopped.active.usage_count);
                let next = Settings::load(Some(dir.path()));
                assert!(!next.active.usage_count, "{point} {write}");
                assert_eq!(
                    next.active.error_reports,
                    Consent::Denied,
                    "{point} {write}"
                );
                let kept = fs::read_dir(dir.path())
                    .unwrap()
                    .any(|entry| fs::read(entry.unwrap().path()).unwrap() == damaged);
                assert!(kept, "{point} {write}");
            }
        }
    }

    #[test]
    fn settings_restored_during_the_recovery_are_used_and_not_overwritten() {
        use crate::store::drill::testing as drill;
        let restored = br#"{"version":2,"authorName":"Ada","usageCountEnabled":false}"#;
        for back in [Some(restored), None] {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("settings.json");
            fs::write(&file, b"damaged").unwrap();
            let place = file.clone();
            let mut first = true;
            drill::on("manifest-temp-written", move || {
                if std::mem::take(&mut first) {
                    match back {
                        Some(bytes) => fs::write(&place, bytes)?,
                        None => fs::remove_file(&place)?,
                    }
                }
                Ok(())
            });
            let store = Settings::load(Some(dir.path()));
            drill::clear();
            assert!(store.writable);
            assert_eq!(store.error, None);
            assert!(!store.active.usage_count);
            assert_eq!(store.saved, read(&file).unwrap());
            if let Some(bytes) = back {
                assert_eq!(store.active.author_name, "Ada");
                assert_eq!(fs::read(&file).unwrap(), bytes);
                assert_eq!(store.startup_notice, None);
            } else {
                assert!(!Settings::load(Some(dir.path())).active.usage_count);
            }
        }
    }

    #[test]
    fn settings_replace_the_damaged_file_when_the_defaults_could_not() {
        use crate::store::drill::{Forced, testing as drill};
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        fs::write(&file, b"damaged").unwrap();
        let mut seen = 0;
        drill::on("manifest-temp-written", move || {
            seen += 1;
            if seen == 2 {
                return Err(io::Error::other(Forced));
            }
            Ok(())
        });
        let store = Settings::load(Some(dir.path()));
        drill::clear();
        assert!(store.writable);
        assert_eq!(store.error, Some("errors.settings.save"));
        let chosen = br#"{"version":2,"usageCountEnabled":true}"#;
        write(&file, store.saved.as_deref(), chosen).unwrap();
        assert!(Settings::load(Some(dir.path())).active.usage_count);
    }

    #[gpui::test]
    fn a_refusal_counts_at_once_and_a_consent_when_it_is_on_disk(cx: &mut gpui::TestAppContext) {
        use crash_report::OBEYED;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let choose = |consent, cx: &mut App| {
            Settings::set_preference(PreferenceEdit::ErrorReports(consent), cx);
        };
        OBEYED.set(Consent::Unknown);
        cx.update(|cx| {
            cx.set_global(Settings::load(Some(dir.path())));
            choose(Consent::Granted, cx);
        });
        assert_eq!(OBEYED.get(), Consent::Unknown, "not written yet");
        cx.run_until_parked();
        assert_eq!(OBEYED.get(), Consent::Granted);

        cx.update(|cx| {
            choose(Consent::Denied, cx);
            assert_eq!(OBEYED.get(), Consent::Denied);
            choose(Consent::Granted, cx);
            choose(Consent::Denied, cx);
        });
        cx.run_until_parked();
        assert_eq!(OBEYED.get(), Consent::Denied, "the last choice holds");

        // The user refuses while the consent is being written.
        cx.update(|cx| {
            choose(Consent::Granted, cx);
            assert!(cx.global::<Settings>().saving);
            choose(Consent::Denied, cx);
        });
        cx.run_until_parked();
        assert_eq!(OBEYED.get(), Consent::Denied);

        // Another program changed the file, so nothing can be saved over it.
        fs::write(&file, r#"{"clientDiagnosticsPreference":"granted"}"#).unwrap();
        cx.update(|cx| choose(Consent::Granted, cx));
        cx.run_until_parked();
        assert_eq!(OBEYED.get(), Consent::Denied, "the consent is not saved");
        cx.update(|cx| {
            choose(Consent::Denied, cx);
        });
        cx.run_until_parked();
        cx.update(Settings::reload);
        cx.run_until_parked();
        assert_eq!(OBEYED.get(), Consent::Denied, "a refusal survives a reload");
        assert_eq!(
            Settings::load(Some(dir.path())).active.error_reports,
            Consent::Denied
        );
    }

    #[gpui::test]
    fn a_refusal_survives_a_retry_while_the_file_cannot_be_read(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let allows = r#"{"usageCountEnabled":true,"clientDiagnosticsPreference":"granted","agentMcpEnabled":true}"#;
        fs::write(&file, allows).unwrap();
        cx.update(|cx| cx.set_global(Settings::load(Some(dir.path()))));
        // A folder in place of the file can be neither read nor written.
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        cx.update(|cx| {
            Settings::set_preference(PreferenceEdit::UsageCount(false), cx);
            Settings::set_preference(PreferenceEdit::ErrorReports(Consent::Denied), cx);
            Settings::set_agent_mcp(false, cx);
        });
        cx.run_until_parked();
        cx.update(Settings::reload);
        cx.run_until_parked();
        assert!(cx.read(|cx| cx.global::<Settings>().error.is_some()));

        fs::remove_dir(&file).unwrap();
        fs::write(&file, allows).unwrap();
        cx.update(Settings::reload);
        let refuses = |active: &Preferences| {
            (
                !active.usage_count,
                active.error_reports == Consent::Denied,
                !active.agent_mcp,
            )
        };
        let shown = cx.read(|cx| refuses(&cx.global::<Settings>().active));
        assert_eq!(shown, (true, true, true));
        cx.run_until_parked();
        let stored = refuses(&Settings::load(Some(dir.path())).active);
        assert_eq!(stored, (true, true, true));
    }

    /// The older Next changes `agentMcpEnabled` alone and keeps what it does not know.
    #[gpui::test]
    fn an_older_next_that_changed_the_switch_leaves_no_yes(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        consent::IS_NEXT.set(true);
        let set = |yes: bool, cx: &mut gpui::TestAppContext| -> Value {
            cx.update(|cx| {
                cx.set_global(Settings::load(Some(dir.path())));
                Settings::set_agent_mcp(yes, cx);
            });
            cx.run_until_parked();
            serde_json::from_slice(&fs::read(&file).unwrap()).unwrap()
        };
        let on = || Settings::load(Some(dir.path())).active.agent_mcp;
        let yes = set(true, cx);
        assert!(on());
        assert!(yes["agentMcpEnabled"] != true, "an older Next stays off");
        for changes in [&[true][..], &[true, false], &[true, false, true]] {
            let mut older = yes.clone();
            for change in changes {
                older["agentMcpEnabled"] = (*change).into();
            }
            fs::write(dir.path().join("settings.json"), older.to_string()).unwrap();
            assert!(!on(), "{older}");
        }
        set(true, cx);
        assert!(on(), "asked again, the yes counts");
        set(false, cx);
        assert!(!on());
        consent::IS_NEXT.set(false);
    }

    /// Switched off, but the file still says on: that holds a quit as the other refusals do.
    #[gpui::test]
    fn external_mcp_switched_off_without_a_save_is_an_unsaved_refusal(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        fs::write(&file, r#"{"agentMcpEnabled":true}"#).unwrap();
        cx.update(|cx| cx.set_global(Settings::load(Some(dir.path()))));
        // The writer never replaces what another program has put there.
        fs::write(&file, b"foreign write").unwrap();
        cx.update(|cx| Settings::set_agent_mcp(false, cx));
        cx.run_until_parked();
        assert!(cx.read(|cx| cx.global::<Settings>().refusal_unsaved()));
    }

    #[gpui::test]
    fn drain_waits_for_edits_made_during_the_final_flush(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let mut drained = cx.update(|cx| {
            cx.set_global(Settings::load(Some(dir.path())));
            Settings::change(1, 1, cx);
            assert!(cx.global::<Settings>().saving);
            // Queue a second edit while the first flush is already in flight.
            Settings::change(3, 1, cx);
            assert!(cx.global::<Settings>().pending);
            Settings::drain(cx)
        });
        cx.run_until_parked();
        assert_eq!(drained.try_recv().unwrap(), Some(true));
        let reloaded = Settings::load(Some(dir.path()));
        assert!(reloaded.active.dark);
        assert_eq!(reloaded.data["defaultZoomPreset"], "fit-height");
    }

    #[test]
    fn author_name_reads_setting_and_falls_back_to_os_user() {
        let configured = Preferences::from_json(&json!({"authorName": "  Alice Reader  "}));
        assert_eq!(configured.author_name, "Alice Reader");

        let fallback = Preferences::from_json(&json!({}));
        assert_eq!(fallback.author_name, os_username());

        let blank = Preferences::from_json(&json!({"authorName": "   "}));
        assert_eq!(blank.author_name, os_username());
    }

    #[gpui::test]
    fn all_kept_stable_preferences_round_trip_and_validate(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        // Seed a file with foreign/deferred keys to verify they are preserved untouched.
        fs::write(
            dir.path().join("settings.json"),
            br#"{"version":2,"clientDiagnosticsPreference":"denied","usageCountEnabled":false,"suppressDefaultViewerPrompt":true,"customFuture":{"k":1},"penPressure":"strong"}"#,
        )
        .unwrap();

        cx.update(|cx| {
            cx.set_global(Settings::load(Some(dir.path())));
            let defaults = &cx.global::<Settings>().active;
            assert_eq!(defaults.default_view_mode, ViewMode::Single);
            assert!(!defaults.equalize_page_widths);
            assert_eq!(defaults.default_annotation_color, DEFAULT_ANNOTATION_COLOR);
            assert!(!defaults.system_title_bar);
            assert_eq!(defaults.tab_memory_policy, TabMemoryPolicy::Conservative);
            assert_eq!(defaults.performance_mode, PerformanceMode::Auto);
            assert!(!defaults.optimize_pdf_on_save_as);
            assert!(!defaults.pen_tablet_mode);
            assert!(!defaults.annotation_keep_active);
            assert_eq!(defaults.pen_pressure, PenPressure::Strong);
            assert_eq!(
                Preferences::from_json(&json!({})).pen_pressure,
                PenPressure::Normal
            );
            assert!(!defaults.unprotected_silenced.original);
            assert!(!defaults.usage_count, "a choice made in Electron stays");
            assert!(Preferences::from_json(&json!({})).usage_count);

            Settings::set_preference(
                PreferenceEdit::DefaultViewMode(ViewMode::FacingFirstSingle),
                cx,
            );
            Settings::set_preference(PreferenceEdit::EqualizePageWidths(true), cx);
            Settings::set_preference(
                PreferenceEdit::DefaultAnnotationColor("  #1A2B3C  ".into()),
                cx,
            );
            Settings::set_preference(PreferenceEdit::AuthorName("  Bob Scholar  ".into()), cx);
            Settings::set_preference(PreferenceEdit::SystemTitleBar(true), cx);
            Settings::set_preference(
                PreferenceEdit::TabMemoryPolicy(TabMemoryPolicy::Aggressive),
                cx,
            );
            Settings::set_preference(PreferenceEdit::PerformanceMode(PerformanceMode::High), cx);
            Settings::set_preference(PreferenceEdit::OptimizePdfOnSaveAs(true), cx);
            Settings::set_preference(PreferenceEdit::PenTabletMode(true), cx);
            Settings::set_preference(PreferenceEdit::AnnotationKeepActive(true), cx);
            Settings::set_preference(PreferenceEdit::SuppressUnencryptedSaveNotice(true), cx);
        });
        cx.run_until_parked();

        let reloaded = Settings::load(Some(dir.path()));
        let active = &reloaded.active;
        assert_eq!(active.default_view_mode, ViewMode::FacingFirstSingle);
        assert!(active.equalize_page_widths);
        assert_eq!(active.default_annotation_color, "#1a2b3c");
        assert_eq!(active.author_name, "Bob Scholar");
        assert!(active.system_title_bar);
        assert_eq!(active.tab_memory_policy, TabMemoryPolicy::Aggressive);
        assert_eq!(active.performance_mode, PerformanceMode::High);
        assert!(active.optimize_pdf_on_save_as);
        assert!(active.pen_tablet_mode);
        assert!(active.annotation_keep_active);
        assert_eq!(active.pen_pressure, PenPressure::Strong);
        assert!(active.unprotected_silenced.original);

        // Verify exact Stable JSON key names and preservation of excluded/foreign keys.
        assert_eq!(reloaded.data["defaultViewMode"], "facing-first-single");
        assert_eq!(reloaded.data["equalizePageWidths"], true);
        assert_eq!(reloaded.data["defaultAnnotationColor"], "#1a2b3c");
        assert_eq!(reloaded.data["authorName"], "Bob Scholar");
        assert_eq!(reloaded.data["systemTitleBar"], true);
        assert_eq!(reloaded.data["tabMemoryPolicy"], "aggressive");
        assert_eq!(reloaded.data["performanceMode"], "high");
        assert_eq!(reloaded.data["optimizePdfOnSaveAs"], true);
        assert_eq!(reloaded.data["penTabletMode"], true);
        assert_eq!(reloaded.data["annotationKeepActive"], true);
        assert_eq!(reloaded.data["penPressure"], "strong");
        assert_eq!(reloaded.data["suppressUnencryptedSaveNotice"], true);
        assert_eq!(reloaded.data["clientDiagnosticsPreference"], "denied");
        assert_eq!(reloaded.data["usageCountEnabled"], false);
        assert_eq!(reloaded.data["suppressDefaultViewerPrompt"], true);
        assert_eq!(reloaded.data["customFuture"]["k"], 1);

        for enabled in [true, false] {
            cx.update(|cx| {
                Settings::set_preference(PreferenceEdit::UsageCount(enabled), cx);
                Settings::set_preference(PreferenceEdit::RememberDocumentView(enabled), cx);
            });
            cx.run_until_parked();
            let reloaded = Settings::load(Some(dir.path()));
            assert_eq!(reloaded.active.usage_count, enabled);
            assert_eq!(reloaded.data["usageCountEnabled"], enabled);
            assert_eq!(reloaded.active.remember_view, enabled);
        }

        assert_eq!(reloaded.active.error_reports, Consent::Denied);
        cx.update(|cx| {
            Settings::set_preference(PreferenceEdit::ErrorReports(Consent::Granted), cx);
        });
        cx.run_until_parked();
        let reloaded = Settings::load(Some(dir.path()));
        assert_eq!(reloaded.active.error_reports, Consent::Granted);
        assert_eq!(reloaded.data["clientDiagnosticsPreference"], "granted");

        // Invalid annotation color falls back to DEFAULT_ANNOTATION_COLOR.
        assert_eq!(
            normalize_annotation_color("not-a-color"),
            DEFAULT_ANNOTATION_COLOR
        );
        assert_eq!(normalize_annotation_color("#fff"), DEFAULT_ANNOTATION_COLOR);
        let bad = Preferences::from_json(&json!({
            "defaultViewMode": "bogus",
            "tabMemoryPolicy": "bogus",
            "performanceMode": "bogus",
            "penPressure": "bogus",
            "defaultAnnotationColor": "bogus",
        }));
        assert_eq!(bad.default_view_mode, ViewMode::Single);
        assert_eq!(bad.tab_memory_policy, TabMemoryPolicy::Conservative);
        assert_eq!(bad.performance_mode, PerformanceMode::Auto);
        assert_eq!(bad.pen_pressure, PenPressure::Normal);
        assert_eq!(bad.default_annotation_color, DEFAULT_ANNOTATION_COLOR);
    }

    #[gpui::test]
    fn recent_annotation_colors_deduplicate_cap_and_round_trip(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            cx.set_global(Settings::load(Some(dir.path())));
            assert!(
                cx.global::<Settings>()
                    .active
                    .recent_annotation_colors
                    .is_empty()
            );
            Settings::remember_annotation_color("not-a-color", cx);
            assert!(
                cx.global::<Settings>()
                    .active
                    .recent_annotation_colors
                    .is_empty()
            );
            for index in 0..12 {
                Settings::remember_annotation_color(&format!("#{index:02x}88cc"), cx);
            }
            // Re-choosing an older colour moves it to the front without duplicates.
            Settings::remember_annotation_color("#0588CC", cx);
        });
        cx.run_until_parked();
        let reloaded = Settings::load(Some(dir.path()));
        assert_eq!(
            reloaded.active.recent_annotation_colors.len(),
            MAX_RECENT_ANNOTATION_COLORS
        );
        assert_eq!(reloaded.active.recent_annotation_colors[0], "#0588cc");
        assert_eq!(reloaded.active.recent_annotation_colors[1], "#0b88cc");
        assert_eq!(
            reloaded
                .active
                .recent_annotation_colors
                .iter()
                .filter(|c| c.as_str() == "#0588cc")
                .count(),
            1
        );
    }

    #[gpui::test]
    fn annotation_styles_round_trip_clamp_and_normalize(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            cx.set_global(Settings::load(Some(dir.path())));
            let defaults = &cx.global::<Settings>().active.annotation_styles;
            assert_eq!(defaults, &AnnotationStyles::default());
            assert_eq!(defaults.highlight_color, None);
            assert_eq!(defaults.shape_fill_color, None);
            assert_eq!(defaults.note_color, "#f59e0b");
            assert_eq!(defaults.text_color, "#111827");
            assert_eq!(defaults.ink_thickness, 1.0);
            assert_eq!(defaults.text_size, 22.0);
            assert_eq!(defaults.shape_stroke_width, 2.0);

            Settings::set_annotation_styles(
                AnnotationStyles {
                    highlight_color: Some("  #AABBCC ".into()),
                    underline_color: Some("not-hex".into()),
                    strikethrough_color: None,
                    squiggly_color: Some("#16A34A".into()),
                    ink_color: Some("#E11D48".into()),
                    shape_color: None,
                    note_color: "#F59E0B".into(),
                    text_color: "invalid".into(),
                    shape_fill_color: Some("transparent".into()),
                    highlight_opacity: 2.5,
                    underline_opacity: -0.2,
                    strikethrough_opacity: f64::NAN,
                    squiggly_opacity: 0.6,
                    ink_opacity: 0.85,
                    shape_opacity: 0.95,
                    ink_thickness: 500.0,
                    text_size: 2.0,
                    shape_stroke_width: 500.0,
                },
                cx,
            );
        });
        cx.run_until_parked();

        let reloaded = Settings::load(Some(dir.path()));
        let styles = &reloaded.active.annotation_styles;
        assert_eq!(styles.highlight_color.as_deref(), Some("#aabbcc"));
        assert_eq!(styles.underline_color, None);
        assert_eq!(styles.strikethrough_color, None);
        assert_eq!(styles.squiggly_color.as_deref(), Some("#16a34a"));
        assert_eq!(styles.ink_color.as_deref(), Some("#e11d48"));
        assert_eq!(styles.shape_color, None);
        assert_eq!(styles.note_color, "#f59e0b");
        assert_eq!(styles.text_color, "#111827");
        assert_eq!(styles.shape_fill_color, None);
        assert_eq!(styles.highlight_opacity, 1.0);
        assert_eq!(styles.underline_opacity, 0.0);
        assert_eq!(styles.strikethrough_opacity, 0.7);
        assert_eq!(styles.squiggly_opacity, 0.6);
        assert_eq!(styles.ink_opacity, 0.85);
        assert_eq!(styles.shape_opacity, 0.95);
        assert_eq!(styles.ink_thickness, STROKE_WIDTH_MAX);
        assert_eq!(styles.text_size, TEXT_SIZE_MIN);
        assert_eq!(styles.shape_stroke_width, STROKE_WIDTH_MAX);

        // Verify camelCase keys on disk.
        let on_disk = &reloaded.data["annotationStyles"];
        assert_eq!(on_disk["highlightColor"], "#aabbcc");
        assert!(on_disk["underlineColor"].is_null());
        assert!(on_disk["shapeFillColor"].is_null());
        assert_eq!(on_disk["inkThickness"], STROKE_WIDTH_MAX);
        assert_eq!(on_disk["textSize"], TEXT_SIZE_MIN);
        assert_eq!(on_disk["shapeStrokeWidth"], STROKE_WIDTH_MAX);
    }

    #[gpui::test]
    fn the_languages_of_the_last_ocr_survive_a_restart(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            cx.set_global(Settings::load(Some(dir.path())));
            assert!(cx.global::<Settings>().active.ocr_languages.is_empty());
            Settings::remember_ocr_languages(&["rus", "eng"], cx);
        });
        cx.run_until_parked();
        let reloaded = Settings::load(Some(dir.path()));
        assert_eq!(reloaded.active.ocr_languages, ["rus", "eng"]);

        // A list written by hand or by another version keeps what this one can read.
        std::fs::write(
            dir.path().join("settings.json"),
            r#"{"lastOcrLanguages": ["deu", "xxx", 7, "deu", "fra", "ita", "spa", "eng"]}"#,
        )
        .unwrap();
        let odd = Settings::load(Some(dir.path()));
        assert_eq!(odd.active.ocr_languages, ["deu", "fra", "ita", "spa"]);
    }

    #[gpui::test]
    fn panel_widths_clamp_at_load_and_round_trip(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        // Bad/non-positive/non-numeric stored values fall back to defaults.
        std::fs::write(
            dir.path().join("settings.json"),
            r#"{"sidebarWidth": "bad", "assistantWidth": -50}"#,
        )
        .unwrap();
        let initial = Settings::load(Some(dir.path()));
        assert_eq!(initial.active.sidebar_width, SIDEBAR_WIDTH_DEFAULT);
        assert_eq!(initial.active.assistant_width, ASSISTANT_WIDTH_DEFAULT);

        cx.update(|cx| {
            cx.set_global(initial);
            Settings::set_preference(PreferenceEdit::SidebarWidth(340.4), cx);
            Settings::set_preference(
                PreferenceEdit::AssistantWidth(ASSISTANT_WIDTH_MAX + 500.0),
                cx,
            );
        });
        cx.run_until_parked();

        let reloaded = Settings::load(Some(dir.path()));
        assert_eq!(reloaded.active.sidebar_width, 340.0);
        assert_eq!(reloaded.active.assistant_width, ASSISTANT_WIDTH_MAX);
        assert_eq!(reloaded.data["sidebarWidth"], 340.0);
        assert_eq!(reloaded.data["assistantWidth"], ASSISTANT_WIDTH_MAX);

        // Out-of-bounds positive values (including N5/N6 saved assistant widths
        // between 240 and 319 before R07.7 raised the minimum to Stable's 320)
        // clamp cleanly on load without resetting to default or quarantining
        // the settings file as damaged.
        for saved in [200, 240, 272] {
            std::fs::write(
                dir.path().join("settings.json"),
                format!(r#"{{"version": 1, "sidebarWidth": 100, "assistantWidth": {saved}}}"#),
            )
            .unwrap();
            let clamped = Settings::load(Some(dir.path()));
            assert!(clamped.writable);
            assert_eq!(clamped.error, None);
            assert!(clamped.startup_notice.is_none());
            assert_eq!(clamped.active.sidebar_width, SIDEBAR_WIDTH_MIN);
            assert_eq!(clamped.active.assistant_width, 320.0);
            assert_eq!(clamped.active.assistant_width, ASSISTANT_WIDTH_MIN);
        }
    }

    #[gpui::test]
    fn unwritable_set_preference_surfaces_error_instead_of_silently_dropping(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        // A directory at settings.json makes settings non-writable.
        std::fs::create_dir(dir.path().join("settings.json")).unwrap();
        let initial = Settings::load(Some(dir.path()));
        assert!(!initial.writable);
        assert_eq!(initial.error, Some("errors.settings.fileUnusable"));

        cx.update(|cx| {
            cx.set_global(initial);
            // Editing a read-only store must keep error visible and not mutate active state.
            let was_dark = cx.global::<Settings>().active.dark;
            Settings::set_preference(PreferenceEdit::Dark(!was_dark), cx);
            let store = cx.global::<Settings>();
            assert_eq!(store.active.dark, was_dark);
            assert_eq!(store.error, Some("errors.settings.fileUnusable"));
        });

        // A non-writable store with no prior error sets errors.settings.save.
        cx.update(|cx| {
            let store = cx.global_mut::<Settings>();
            store.error = None;
            Settings::set_preference(PreferenceEdit::Dark(true), cx);
            assert_eq!(cx.global::<Settings>().error, Some("errors.settings.save"));
        });
    }

    #[gpui::test]
    fn reload_recovers_from_failed_load_and_notifies_observers(cx: &mut gpui::TestAppContext) {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        // Simulate an unreadable settings location (directory at settings.json).
        fs::create_dir(&file).unwrap();
        let initial = Settings::load(Some(dir.path()));
        assert!(!initial.writable);
        assert_eq!(initial.error, Some("errors.settings.fileUnusable"));

        let notifications = Arc::new(AtomicUsize::new(0));
        let notifications_clone = notifications.clone();
        let _observer = cx.update(|cx| {
            cx.set_global(initial);
            cx.observe_global::<Settings>(move |_| {
                notifications_clone.fetch_add(1, Ordering::SeqCst);
            })
        });

        // Fix the underlying storage and reload.
        fs::remove_dir(&file).unwrap();
        fs::write(
            &file,
            br#"{"version":2,"theme":"dark","locale":"fr","authorName":"Ada","defaultZoomPreset":"125"}"#,
        )
        .unwrap();

        cx.update(Settings::reload);

        assert!(
            notifications.load(Ordering::SeqCst) >= 1,
            "Settings::reload must notify global Settings observers"
        );
        cx.read(|cx| {
            let store = cx.global::<Settings>();
            assert!(store.writable);
            assert_eq!(store.error, None);
            assert!(store.active.dark);
            assert_eq!(store.active.author_name, "Ada");
            assert_eq!(ZOOMS[store.active.zoom], "125");
            assert_eq!(LANGUAGES[store.active.strings.language].0, "fr");
            // Nothing was sent while the file could not be read. That was not the user's answer.
            assert_eq!(store.active.error_reports, Consent::Unknown);
        });
    }

    #[test]
    fn cut_01637_replace_recovers_settings_and_refuses_unsettleable_journal() {
        // 1. No journal and no file -> defaults, writable, no notice.
        let empty = tempfile::tempdir().unwrap();
        let fresh = Settings::load(Some(empty.path()));
        assert!(fresh.writable);
        assert!(!fresh.active.dark);
        assert_eq!(fresh.error, None);
        assert_eq!(fresh.startup_notice, None);

        // 2. Cut 0.1.637 replace with exact v1 journal and moved backup -> old content restored,
        // journal and backup gone.
        let recovered_dir = tempfile::tempdir().unwrap();
        let file = recovered_dir.path().join("settings.json");
        let old = br#"{"version":2,"theme":"dark","authorName":"Recovered User","usageCountEnabled":false}"#;
        let staged = br#"{"version":2,"theme":"light","authorName":"New User"}"#;
        let (backup, journal) = crate::store::replace::write_cut_01637_replace(&file, old, staged);
        assert!(!file.exists());
        let loaded = Settings::load(Some(recovered_dir.path()));
        assert!(loaded.writable);
        assert_eq!(loaded.error, None);
        assert_eq!(loaded.startup_notice, None);
        assert!(loaded.active.dark);
        assert_eq!(loaded.active.author_name, "Recovered User");
        assert!(!loaded.active.usage_count);
        assert_eq!(fs::read(&file).unwrap(), old);
        assert!(!journal.exists());
        assert!(!backup.exists());

        // 3. Unsettleable journals (missing backup, tampered backup, malformed journal) ->
        // unreadable, nothing written, existing storage notice, journal/backup kept intact.
        for case in ["missing-backup", "tampered-backup", "malformed-journal"] {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("settings.json");
            let (backup, journal) =
                crate::store::replace::write_cut_01637_replace(&file, old, staged);
            match case {
                "missing-backup" => fs::remove_file(&backup).unwrap(),
                "tampered-backup" => fs::write(&backup, b"tampered").unwrap(),
                "malformed-journal" => fs::write(&journal, b"{broken").unwrap(),
                _ => unreachable!(),
            }
            let journal_before = fs::read(&journal).unwrap();
            let backup_before = fs::read(&backup).ok();
            let unreadable = Settings::load(Some(dir.path()));
            assert!(!unreadable.writable, "{case}");
            assert!(!unreadable.active.usage_count, "{case}");
            assert_eq!(unreadable.active.error_reports, Consent::Denied, "{case}");
            assert_eq!(
                unreadable.error,
                Some("errors.settings.fileUnusable"),
                "{case}"
            );
            assert_eq!(
                unreadable.startup_notice,
                Some(StartupNotice::FileUnusable),
                "{case}"
            );
            assert!(!file.exists(), "{case}");
            assert_eq!(fs::read(&journal).unwrap(), journal_before, "{case}");
            assert_eq!(fs::read(&backup).ok(), backup_before, "{case}");
        }

        // 4. Non-missing settings.json with a stray journal beside it -> file read as-is, journal untouched.
        let present_dir = tempfile::tempdir().unwrap();
        let present_file = present_dir.path().join("settings.json");
        let stray_journal = crate::store::replace::journal_path(&present_file);
        fs::write(&present_file, old).unwrap();
        fs::write(&stray_journal, b"{stray").unwrap();
        let present = Settings::load(Some(present_dir.path()));
        assert!(present.writable);
        assert!(present.active.dark);
        assert_eq!(fs::read(&stray_journal).unwrap(), b"{stray");
    }

    #[test]
    fn damaged_recent_annotation_colors_json_is_ignored_or_filtered() {
        let cases: [(&str, serde_json::Value, Vec<&str>); 3] = [
            ("number", serde_json::json!(42), vec![]),
            ("object", serde_json::json!({"a": 1}), vec![]),
            (
                "mixed array",
                serde_json::json!([
                    "#123",
                    null,
                    99,
                    "#ZZZZZZ",
                    "  #AABBCC ",
                    "#aabbcc",
                    "#09a570"
                ]),
                vec!["#aabbcc", "#09a570"],
            ),
        ];
        for (label, raw, expected) in cases {
            let dir = tempfile::tempdir().unwrap();
            let payload = serde_json::json!({
                "version": 2,
                "recentAnnotationColors": raw,
            });
            fs::write(
                dir.path().join("settings.json"),
                serde_json::to_vec(&payload).unwrap(),
            )
            .unwrap();
            let loaded = Settings::load(Some(dir.path()));
            assert!(loaded.writable, "{label}: settings must stay writable");
            assert_eq!(loaded.error, None, "{label}: must not surface a load error");
            let expected: Vec<String> = expected.into_iter().map(str::to_owned).collect();
            assert_eq!(
                loaded.active.recent_annotation_colors, expected,
                "{label}: sanitized recent colors mismatch"
            );
        }
    }

    #[test]
    fn hex_rgb_parsing_is_strict_and_normalizes_shorthand() {
        assert_eq!(parse_hex_rrggbb("#0123Ab"), Some(0x0123ab));
        assert_eq!(parse_hex_rrggbb(" #0123Ab "), Some(0x0123ab));
        assert_eq!(parse_hex_rrggbb("#fff"), None);
        assert_eq!(parse_hex_rrggbb_exact("#0123Ab"), Some(0x0123ab));
        assert_eq!(parse_hex_rrggbb_exact(" #0123Ab "), None);
        assert_eq!(parse_hex_rrggbb_exact("#fff"), None);
        assert_eq!(
            normalize_hex_color_opt(" #0123Ab ").as_deref(),
            Some("#0123ab")
        );
        assert_eq!(normalize_hex_color_opt("#fff"), None);
        assert_eq!(parse_hex_rgb("#0123Ab"), Some(0x0123ab));
        assert_eq!(parse_hex_rgb(" #aBc "), Some(0xaabbcc));
        assert_eq!(parse_hex_rgb("#fff"), Some(0xffffff));
        assert_eq!(normalize_hex_rgb_opt(" #0fA "), Some("#00ffaa".to_owned()));
        assert_eq!(normalize_hex_rgb_opt("#1D4ED8"), Some("#1d4ed8".to_owned()));
        for invalid in [
            "",
            "red",
            "123456",
            "#+12345",
            "#-12345",
            "#12",
            "#1234",
            "#12345",
            "#fffffff",
            "#11223344",
            "#gggggg",
        ] {
            assert_eq!(parse_hex_rrggbb(invalid), None, "{invalid:?}");
            assert_eq!(parse_hex_rrggbb_exact(invalid), None, "{invalid:?}");
            assert_eq!(parse_hex_rgb(invalid), None, "{invalid:?}");
            assert_eq!(normalize_hex_rgb_opt(invalid), None, "{invalid:?}");
        }
    }
}
