//! EVB Assistant and external automation (M23, section 12).
pub mod attachments;
pub mod bridge;
pub mod chat;
pub mod codex_registration;
pub(crate) mod consent;
pub mod foreign_config;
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
mod shell_environment;
pub mod token;
pub mod usage;
pub mod workspace;

/// Provider text for display: anything shaped like a token or key is cut,
/// and the result is bounded (12.1: no token in diagnostics).
pub fn sanitize(text: &str) -> String {
    let mut out = String::new();
    for word in text.split_inclusive(char::is_whitespace) {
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
