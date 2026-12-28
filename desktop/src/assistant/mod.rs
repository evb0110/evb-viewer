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

/// Owned only by one launch and its outstanding readers. Secret arguments may
/// be split or normalized by the CLI, so their diagnostics cannot be quoted.
#[derive(Clone, Default)]
pub(crate) struct Diagnostics {
    values: std::sync::Arc<[String]>,
    private: bool,
}

impl Diagnostics {
    fn new(mut values: Vec<String>, secret_args: bool) -> Self {
        if secret_args
            || values
                .iter()
                .any(|v| v.trim().len() < 4 || v.contains(['\n', '\r']))
        {
            return Self {
                private: true,
                ..Self::default()
            };
        }
        values = values.into_iter().map(|v| v.trim().to_owned()).collect();
        values.sort_by_key(|v| std::cmp::Reverse(v.len()));
        values.dedup();
        Self {
            values: values.into(),
            private: false,
        }
    }

    /// An empty result selects the existing localized failure explanation.
    fn filter(&self, text: &str) -> String {
        if self.private {
            return String::new();
        }
        let mut clean = text.to_owned();
        for secret in self.values.iter() {
            clean = clean.replace(secret.as_str(), "[redacted]");
        }
        sanitize(&clean)
    }
}

/// Strip token-shaped words and bound the displayed diagnostic.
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
