//! Packaging supplies the tag without "v". Development builds report the
//! crate version (D12). That fallback is never an updater credential.
pub use evb_updater::{APP_VERSION, Identity, build_info};

pub const NEXT_NAME: &str = Identity::Next.product_name();

// Product identity and packaging are independent. Only local development
// builds accept diagnostic overrides for the store, traces and crash drills.
pub fn is_packaged() -> bool {
    Identity::THIS_BUILD != Identity::Development
}

pub fn product_name() -> &'static str {
    Identity::THIS_BUILD.product_name()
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
