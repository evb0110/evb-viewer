//! What a wheel notch or a pinch does to the page, after Electron's
//! `documentWheelInteraction.ts`.
use gpui::Modifiers;

/// Zoom per wheel pixel: a pinch's rate, and Ctrl-wheel's, which Windows and
/// Linux touchpads send for a pinch.
const SENSITIVITY: f64 = 0.0016;
/// Command-wheel is a deliberate zoom, so it covers more scale per pixel (#2510).
const COMMAND_GAIN: f64 = 2.5;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Intent {
    /// Move the page by the event's own deltas.
    Scroll,
    /// Multiply the zoom by `exp(dy * rate)`, `dy` positive toward the user.
    Zoom { rate: f64 },
}

impl Intent {
    pub(super) fn zooms(self) -> bool {
        matches!(self, Intent::Zoom { .. })
    }
}

/// Command zooms everywhere and Ctrl zooms off macOS, where Ctrl-wheel is
/// left to scrolling as Electron leaves it to the system.
pub(super) fn intent(modifiers: Modifiers, mac: bool) -> Intent {
    if modifiers.platform {
        Intent::Zoom {
            rate: SENSITIVITY * COMMAND_GAIN,
        }
    } else if modifiers.control && !mac {
        Intent::Zoom { rate: SENSITIVITY }
    } else {
        Intent::Scroll
    }
}

/// The zoom factor of one pinch update. GPUI reports the change in scale on
/// every platform: 0.1 is a tenth larger. The page follows the fingers, the
/// rate Ctrl-wheel takes from a Windows or Linux touchpad pinch.
pub(super) fn pinch_factor(delta: f32) -> Option<f64> {
    let factor = 1.0 + f64::from(delta);
    (factor.is_finite() && factor > 0.0 && factor != 1.0).then_some(factor)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(control: bool, platform: bool, shift: bool) -> Modifiers {
        Modifiers {
            control,
            platform,
            shift,
            ..Default::default()
        }
    }

    #[test]
    fn the_wheel_follows_electron_across_modifiers_and_systems() {
        let pinch = Intent::Zoom { rate: SENSITIVITY };
        let command = Intent::Zoom {
            rate: SENSITIVITY * COMMAND_GAIN,
        };
        // (control, platform, shift), macOS, other systems.
        let table = [
            ((false, false, false), Intent::Scroll, Intent::Scroll),
            ((false, false, true), Intent::Scroll, Intent::Scroll),
            ((true, false, false), Intent::Scroll, pinch),
            ((true, false, true), Intent::Scroll, pinch),
            ((false, true, false), command, command),
            ((true, true, false), command, command),
            ((false, true, true), command, command),
        ];
        for ((control, platform, shift), mac, other) in table {
            let modifiers = held(control, platform, shift);
            assert_eq!(intent(modifiers, true), mac, "macOS {modifiers:?}");
            assert_eq!(intent(modifiers, false), other, "other {modifiers:?}");
        }
        let alt = Modifiers {
            alt: true,
            ..Default::default()
        };
        assert_eq!(intent(alt, true), Intent::Scroll);
        assert_eq!(intent(alt, false), Intent::Scroll);
    }

    #[test]
    fn a_pinch_scales_by_its_own_change_and_ignores_impossible_ones() {
        assert_eq!(pinch_factor(0.1), Some(1.0 + f64::from(0.1_f32)));
        assert_eq!(pinch_factor(-0.5), Some(0.5));
        assert_eq!(pinch_factor(0.0), None, "a gesture's start and end");
        assert_eq!(pinch_factor(-1.0), None);
        assert_eq!(pinch_factor(f32::NAN), None);
        assert_eq!(pinch_factor(f32::INFINITY), None);
    }
}
