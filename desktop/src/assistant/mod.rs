//! EVB Assistant and external automation (M23, section 12).
pub mod attachments;
pub mod bridge;
pub mod chat;
pub mod codex_registration;
pub(crate) mod consent;
pub mod http;
pub mod limits;
pub mod mcp;
pub mod models;
pub mod panel;
pub mod process;
pub mod providers;
pub mod proxy;
pub mod runtime;
pub mod scope;
pub mod secrets;
pub mod server;
pub(crate) mod shell_environment;
pub mod token;
pub mod usage;
pub mod workspace;

use std::sync::{LazyLock, RwLock};

static KNOWN_SECRETS: LazyLock<RwLock<Vec<String>>> = LazyLock::new(|| RwLock::new(Vec::new()));

/// Records configured secret values so provider diagnostics redact them before
/// reaching the window or logs.
pub(crate) fn register_secrets(values: &[String]) {
    let mut store = KNOWN_SECRETS
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut changed = false;
    for raw in values {
        for candidate in [raw.as_str(), raw.trim()] {
            if candidate.len() >= 4 && !store.iter().any(|existing| existing == candidate) {
                store.push(candidate.to_owned());
                changed = true;
            }
        }
    }
    if changed {
        store.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    }
}

#[cfg(not(test))]
pub(crate) fn clear_secrets() {
    if let Ok(mut store) = KNOWN_SECRETS.write() {
        store.clear();
    }
}

/// Provider text for display: configured secret values and anything shaped like
/// a token or key are cut, and the result is bounded (12.1: no token in diagnostics).
pub fn sanitize(text: &str) -> String {
    let mut redacted = text.to_owned();
    let known = KNOWN_SECRETS
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for secret in known.iter() {
        if redacted.contains(secret.as_str()) {
            redacted = redacted.replace(secret.as_str(), "[redacted]");
        }
    }
    drop(known);
    let mut out = String::new();
    for word in redacted.split_inclusive(char::is_whitespace) {
        let core = word.trim_end();
        let long_hex = core.len() >= 32 && core.bytes().all(|b| b.is_ascii_hexdigit());
        let keyish = core.len() >= 20
            && (core.starts_with("sk-")
                || core.starts_with("Bearer")
                || core.contains("token=")
                || core.starts_with("ey"));
        if long_hex || keyish {
            out.push_str("[redacted]");
            out.push_str(&word[core.len()..]);
        } else {
            out.push_str(word);
        }
    }
    let trimmed = out.trim();
    if trimmed.chars().count() > 600 {
        format!("{}…", trimmed.chars().take(600).collect::<String>())
    } else {
        trimmed.to_owned()
    }
}
