use gpui::WindowAppearance;
use objc2_app_kit::{
    NSAppearance, NSAppearanceName, NSAppearanceNameAccessibilityHighContrastAqua,
    NSAppearanceNameAccessibilityHighContrastDarkAqua,
    NSAppearanceNameAccessibilityHighContrastVibrantDark,
    NSAppearanceNameAccessibilityHighContrastVibrantLight, NSAppearanceNameAqua,
    NSAppearanceNameDarkAqua, NSAppearanceNameVibrantDark, NSAppearanceNameVibrantLight,
};

pub(crate) fn window_appearance_from_native(appearance: Option<&NSAppearance>) -> WindowAppearance {
    let Some(appearance) = appearance else {
        return WindowAppearance::Light;
    };
    window_appearance_from_name(&appearance.name())
}

fn window_appearance_from_name(name: &NSAppearanceName) -> WindowAppearance {
    // SAFETY: AppKit exports these NSAppearanceName constants for the life of the process.
    unsafe {
        if name == NSAppearanceNameVibrantLight
            || name == NSAppearanceNameAccessibilityHighContrastVibrantLight
        {
            WindowAppearance::VibrantLight
        } else if name == NSAppearanceNameVibrantDark
            || name == NSAppearanceNameAccessibilityHighContrastVibrantDark
        {
            WindowAppearance::VibrantDark
        } else if name == NSAppearanceNameAqua
            || name == NSAppearanceNameAccessibilityHighContrastAqua
        {
            WindowAppearance::Light
        } else if name == NSAppearanceNameDarkAqua
            || name == NSAppearanceNameAccessibilityHighContrastDarkAqua
        {
            WindowAppearance::Dark
        } else {
            println!("unknown appearance: {:?}", name);
            WindowAppearance::Light
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn high_contrast_appearances_keep_light_or_dark_mode() {
        // SAFETY: AppKit NSAppearanceName statics are valid for the process lifetime.
        unsafe {
            assert_eq!(
                window_appearance_from_name(NSAppearanceNameAqua),
                WindowAppearance::Light
            );
            assert_eq!(
                window_appearance_from_name(NSAppearanceNameAccessibilityHighContrastAqua),
                WindowAppearance::Light
            );
            assert_eq!(
                window_appearance_from_name(NSAppearanceNameDarkAqua),
                WindowAppearance::Dark
            );
            assert_eq!(
                window_appearance_from_name(NSAppearanceNameAccessibilityHighContrastDarkAqua),
                WindowAppearance::Dark
            );
            assert_eq!(
                window_appearance_from_name(NSAppearanceNameVibrantLight),
                WindowAppearance::VibrantLight
            );
            assert_eq!(
                window_appearance_from_name(NSAppearanceNameAccessibilityHighContrastVibrantLight),
                WindowAppearance::VibrantLight
            );
            assert_eq!(
                window_appearance_from_name(NSAppearanceNameVibrantDark),
                WindowAppearance::VibrantDark
            );
            assert_eq!(
                window_appearance_from_name(NSAppearanceNameAccessibilityHighContrastVibrantDark),
                WindowAppearance::VibrantDark
            );
        }
    }
}
