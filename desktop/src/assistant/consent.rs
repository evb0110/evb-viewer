//! How the settings file keeps the user's yes to External MCP.
//!
//! EVB Viewer saves `ENABLED` after the yes. EVB Viewer Next saved it when its question opened, so in
//! its files `ENABLED` is no yes, whatever else they hold. There `ALLOWED` without `ENABLED` is one.
//! An older Next, which knows only `ENABLED`, puts it back with every change it makes. So the user is
//! asked again after a change there, and an older Next that reads a yes of this one stays off.
use serde_json::Value;

pub(crate) const ENABLED: &str = "agentMcpEnabled";
pub(crate) const ALLOWED: &str = "agentMcpAllowed";

/// `settings` are those of EVB Viewer Next.
pub(crate) fn given_in_next(settings: &Value) -> bool {
    settings[ALLOWED] == true && settings.get(ENABLED).is_none()
}

/// Whether the settings of this app hold a yes.
pub(crate) fn given(settings: &Value) -> bool {
    if is_next() {
        given_in_next(settings)
    } else {
        settings[ENABLED] == true
    }
}

/// Puts the user's answer into the settings of this app.
pub(crate) fn record(settings: &mut Value, yes: bool) {
    if !is_next() {
        settings[ENABLED] = yes.into();
        return;
    }
    settings[ALLOWED] = yes.into();
    if yes && let Some(settings) = settings.as_object_mut() {
        settings.remove(ENABLED);
    } else {
        settings[ENABLED] = false.into();
    }
}

#[cfg(not(test))]
pub(crate) fn is_next() -> bool {
    crate::version::product_name() == crate::version::NEXT_NAME
}

#[cfg(test)]
thread_local!(pub(crate) static IS_NEXT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });

/// Tests run as neither product.
#[cfg(test)]
pub(crate) fn is_next() -> bool {
    IS_NEXT.get()
}
