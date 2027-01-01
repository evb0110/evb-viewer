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
