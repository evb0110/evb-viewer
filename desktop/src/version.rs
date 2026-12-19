//! Packaging supplies the tag without "v". Development builds report the
//! crate version (D12). That fallback is never an updater credential.
pub const APP_VERSION: &str = match option_env!("EVB_APP_VERSION") {
    Some(version) if !version.is_empty() => version,
    _ => env!("CARGO_PKG_VERSION"),
};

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
