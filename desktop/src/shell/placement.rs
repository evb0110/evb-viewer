//! A native frame in GPUI logical pixels. macOS coordinates are display-local.
use gpui::{
    App, Bounds, DisplayId, Pixels, PlatformDisplay, Window, WindowBounds, point, px, size,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const DEFAULT_SIZE: (f32, f32) = (1000., 800.);
/// Keeps the collapsed toolbar, status bar and Linux CSD inset usable. The platform goes below it
/// where the monitor has less room.
pub const MIN_WINDOW_SIZE: (f32, f32) = (480., 320.);

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Mode {
    Normal,
    Maximized,
    Fullscreen,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Placement {
    display: Option<String>,
    mode: Mode,
    bounds: Bounds<Pixels>,
    /// In the checkpoint of an update restart on macOS: the system's number of the window of
    /// another app directly above this one, 0 without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub below: Option<u32>,
}

fn display_key(display: &dyn PlatformDisplay) -> Option<String> {
    display.uuid().ok().map(|id| id.to_string())
}

fn valid_size((w, h): (f32, f32)) -> bool {
    (1. ..=65536.).contains(&w) && (1. ..=65536.).contains(&h)
}

impl Placement {
    pub fn decode(value: &Value) -> Option<Self> {
        let placement: Self = serde_json::from_value(value.clone()).ok()?;
        placement.checked()
    }

    pub fn optional<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Self>, D::Error> {
        Ok(Self::decode(&Value::deserialize(d)?))
    }

    fn checked(self) -> Option<Self> {
        let Bounds { origin, size } = self.bounds;
        (valid_size((size.width.into(), size.height.into()))
            && f32::from(origin.x).abs() <= 1_000_000.
            && f32::from(origin.y).abs() <= 1_000_000.
            && self.display.as_ref().is_none_or(|key| key.len() <= 64))
        .then_some(self)
    }

    /// Native zoom and fullscreen transitions can finish after the first checkpoint.
    pub fn initial(bounds: WindowBounds, display: Option<DisplayId>, cx: &App) -> Self {
        Self {
            display: display
                .and_then(|id| cx.find_display(id))
                .and_then(|d| display_key(d.as_ref())),
            mode: match bounds {
                WindowBounds::Maximized(_) => Mode::Maximized,
                WindowBounds::Fullscreen(_) => Mode::Fullscreen,
                WindowBounds::Windowed(_) => Mode::Normal,
            },
            bounds: bounds.get_bounds(),
            below: None,
        }
    }

    pub fn capture(window: &Window, previous: &Self, cx: &App) -> Option<Self> {
        if !window.is_visible() {
            return None;
        }
        let display = window.display(cx)?;
        let (mode, bounds) = match window.window_bounds() {
            // Linux reports the enlarged frame. Win32 already supplies rcNormalPosition.
            WindowBounds::Fullscreen(_) if cfg!(target_os = "linux") => {
                (Mode::Fullscreen, previous.bounds)
            }
            WindowBounds::Maximized(_) if cfg!(target_os = "linux") => {
                (Mode::Maximized, previous.bounds)
            }
            WindowBounds::Fullscreen(bounds) => (Mode::Fullscreen, bounds),
            WindowBounds::Maximized(bounds) => (Mode::Maximized, bounds),
            WindowBounds::Windowed(bounds)
                if cfg!(target_os = "macos") && window.is_maximized() =>
            {
                (Mode::Maximized, bounds)
            }
            WindowBounds::Windowed(bounds) => (Mode::Normal, bounds),
        };
        Self {
            display: display_key(display.as_ref()),
            mode,
            bounds,
            below: None,
        }
        .checked()
    }

    pub fn cascade(mut self) -> Self {
        self.mode = Mode::Normal;
        self.bounds.origin += point(px(24.), px(24.));
        self
    }

    pub fn opening(
        saved: Option<Self>,
        explicit: Option<(f32, f32)>,
        cx: &App,
    ) -> (Option<DisplayId>, WindowBounds) {
        let saved = saved.filter(|_| explicit.is_none());
        let display = saved
            .as_ref()
            .and_then(|p| p.display.as_ref())
            .and_then(|key| {
                cx.displays()
                    .into_iter()
                    .find(|d| display_key(d.as_ref()).as_ref() == Some(key))
            })
            .or_else(|| cx.primary_display());
        let visible = display
            .as_ref()
            .map(|d| d.visible_bounds())
            .unwrap_or_else(|| {
                Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(DEFAULT_SIZE.0), px(DEFAULT_SIZE.1)),
                )
            });
        (
            display.map(|d| d.id()),
            Self::resolve(saved, explicit, visible),
        )
    }

    fn resolve(
        saved: Option<Self>,
        explicit: Option<(f32, f32)>,
        visible: Bounds<Pixels>,
    ) -> WindowBounds {
        let (mode, mut bounds) = if let Some(p) = saved.filter(|_| explicit.is_none()) {
            // Full screen shows no controls, so it is for this session only.
            let mode = match p.mode {
                Mode::Fullscreen => Mode::Maximized,
                mode => mode,
            };
            (mode, p.bounds)
        } else {
            let (w, h) = explicit.filter(|s| valid_size(*s)).unwrap_or(DEFAULT_SIZE);
            let dimensions = size(px(w), px(h));
            let origin = visible.center() - point(dimensions.width / 2., dimensions.height / 2.);
            (
                if explicit.is_some() {
                    Mode::Normal
                } else {
                    Mode::Maximized
                },
                Bounds::new(origin, dimensions),
            )
        };
        // AppKit zoom: toggles. Give it the final frame directly, including for tiled windows.
        if cfg!(target_os = "macos") && mode == Mode::Maximized {
            return WindowBounds::Windowed(visible);
        }
        let (w, h) = MIN_WINDOW_SIZE;
        bounds.size.width = bounds.size.width.max(px(w)).min(visible.size.width);
        bounds.size.height = bounds.size.height.max(px(h)).min(visible.size.height);
        bounds.origin.x = bounds
            .origin
            .x
            .max(visible.origin.x)
            .min(visible.origin.x + (visible.size.width - bounds.size.width));
        bounds.origin.y = bounds
            .origin
            .y
            .max(visible.origin.y)
            .min(visible.origin.y + (visible.size.height - bounds.size.height));
        match mode {
            Mode::Normal => WindowBounds::Windowed(bounds),
            Mode::Maximized | Mode::Fullscreen => WindowBounds::Maximized(bounds),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    fn saved(mode: Mode) -> Placement {
        Placement {
            mode,
            display: Some("disconnected".into()),
            bounds: rect(65., 77., 860., 540.),
            below: None,
        }
    }

    #[test]
    fn placement_modes_and_explicit_default_size() {
        let area = rect(0., 30., 1600., 1000.);
        let full = saved(Mode::Fullscreen);
        let maximized = saved(Mode::Maximized);
        let resolve = |p| Placement::resolve(p, None, area);
        assert_eq!(
            resolve(Some(full.clone().cascade())),
            WindowBounds::Windowed(rect(89., 101., 860., 540.))
        );
        assert_eq!(
            Placement::resolve(Some(full.clone()), Some(DEFAULT_SIZE), area),
            WindowBounds::Windowed(rect(300., 130., 1000., 800.))
        );
        if cfg!(target_os = "macos") {
            assert_eq!(resolve(None), WindowBounds::Windowed(area));
            assert_eq!(resolve(Some(maximized)), WindowBounds::Windowed(area));
            assert_eq!(resolve(Some(full)), WindowBounds::Windowed(area));
        } else {
            assert_eq!(
                resolve(None),
                WindowBounds::Maximized(rect(300., 130., 1000., 800.))
            );
            assert_eq!(
                resolve(Some(maximized.clone())),
                WindowBounds::Maximized(maximized.bounds)
            );
            assert_eq!(
                resolve(Some(full.clone())),
                WindowBounds::Maximized(full.bounds)
            );
        }
    }

    #[test]
    fn placement_clamps_to_a_smaller_display_with_a_negative_origin() {
        let area = rect(-1200., -400., 1200., 760.);
        let mut p = saved(Mode::Normal);
        p.bounds = rect(-3000., 100., 1800., 900.);
        assert_eq!(
            Placement::resolve(Some(p.clone()), None, area),
            WindowBounds::Windowed(area)
        );
        p.bounds = rect(200., -900., 80., 30.);
        assert_eq!(
            Placement::resolve(Some(p), None, area),
            WindowBounds::Windowed(rect(-480., -400., 480., 320.))
        );
    }

    #[gpui::test]
    fn placement_uses_primary_when_display_disappears(cx: &mut gpui::TestAppContext) {
        cx.read(|cx| {
            let display = cx.primary_display().unwrap();
            let mut p = saved(Mode::Normal);
            p.bounds = rect(5000., 5000., 860., 540.);
            let (id, bounds) = Placement::opening(Some(p), None, cx);
            assert_eq!(id, Some(display.id()));
            assert_eq!(
                bounds.get_bounds().bottom_right(),
                display.visible_bounds().bottom_right()
            );
        });
    }

    #[test]
    fn placement_rejects_nonfinite_and_absurd_dimensions() {
        for n in [f32::NAN, f32::INFINITY, -1., 1e30] {
            let mut p = saved(Mode::Normal);
            p.bounds.size.width = px(n);
            assert!(p.checked().is_none());
        }
    }
}
