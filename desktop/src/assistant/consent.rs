//! Whether a stored "on" of External MCP is a yes of the user.
//!
//! EVB Viewer saves the switch after the yes. EVB Viewer Next saved it when its question opened, so
//! its files can hold a question that nobody answered. There only `ALLOWED` is a yes.
use serde_json::Value;

pub(crate) const ENABLED: &str = "agentMcpEnabled";
pub(crate) const ALLOWED: &str = "agentMcpAllowed";

/// `settings` are those of EVB Viewer Next.
pub(crate) fn given_in_next(settings: &Value) -> bool {
    settings[ENABLED] == true && settings[ALLOWED] == true
}

/// Makes the settings this app loads say yes only if the user did.
pub(crate) fn settle(settings: &mut Value) {
    if settings[ENABLED] == true && is_next() && !given_in_next(settings) {
        settings[ENABLED] = false.into();
    }
}

#[cfg(not(test))]
fn is_next() -> bool {
    crate::version::product_name() == crate::version::NEXT_NAME
}

#[cfg(test)]
thread_local!(pub(crate) static IS_NEXT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });

/// Tests run as neither product.
#[cfg(test)]
fn is_next() -> bool {
    IS_NEXT.get()
}
