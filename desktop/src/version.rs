//! Packaging supplies the tag without "v". Development builds report the
//! crate version (D12). That fallback is never an updater credential.
pub use evb_updater::{APP_VERSION, build_info};

pub const NEXT_NAME: &str = "EVB Viewer Next";

/// The name of the installed desktop file without its ending. Windows carry it on Linux, so that
/// a dock or taskbar finds the program's name and icon.
pub const APP_ID: &str = "evb-viewer-next";

// Product identity and packaging are independent. Only local development
// builds accept diagnostic overrides for the store, traces and crash drills.
pub fn is_packaged() -> bool {
    matches!(
        option_env!("EVB_APP_DISTRIBUTION"),
        Some("direct" | "store")
    ) && evb_updater::ReleaseTag::this_build().is_some()
}

pub fn product_name() -> &'static str {
    match option_env!("EVB_APP_DISTRIBUTION") {
        Some("store") if evb_updater::ReleaseTag::this_build().is_some() => "EVB Viewer",
        _ => NEXT_NAME,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn displayed_version_matches_packaging_and_helper() {
        let pin = option_env!("EVB_APP_VERSION").filter(|s| !s.is_empty());
        assert_eq!(APP_VERSION, pin.unwrap_or(env!("CARGO_PKG_VERSION")));
        assert_eq!(
            evb_updater::ReleaseTag::this_build(),
            pin.and_then(evb_updater::ReleaseTag::parse_version)
        );
    }
}
