//! Whether a stored "on" of External MCP is a yes of the user.
//!
//! EVB Viewer saves the switch after the yes. EVB Viewer Next saved it when its question opened, so
//! its files can hold a question that nobody answered. There the yes is known by `ALLOWED`, or, from
//! before that key, by the entry that only a yes put into Codex's settings.
use super::{codex_registration::Codex, server};
use serde_json::Value;

pub(crate) const ENABLED: &str = "agentMcpEnabled";
pub(crate) const ALLOWED: &str = "agentMcpAllowed";

/// `settings` are those of EVB Viewer Next.
pub(crate) fn given_in_next(settings: &Value) -> bool {
    settings[ENABLED] == true && (settings[ALLOWED] == true || is_registered())
}

/// Makes the settings this app loads say yes only if the user did.
pub(crate) fn settle(settings: &mut Value) {
    if settings[ENABLED] == true && is_next() {
        let given = given_in_next(settings);
        settings[ENABLED] = given.into();
        settings[ALLOWED] = given.into();
    }
}

fn has_entry(config: &str) -> bool {
    let header = format!("[mcp_servers.{}]", server::NEXT_SERVER);
    config.lines().any(|line| line.trim() == header)
}

#[cfg(not(test))]
fn is_next() -> bool {
    crate::version::product_name() == crate::version::NEXT_NAME
}

#[cfg(not(test))]
fn is_registered() -> bool {
    let codex = Codex {
        program: Default::default(),
        env: std::env::vars_os().collect(),
    };
    std::fs::read_to_string(codex.config_path()).is_ok_and(|config| has_entry(&config))
}

#[cfg(test)]
pub(crate) use double::{Next, is_next, is_registered};

/// Tests run as neither product and never read the developer's own Codex settings.
#[cfg(test)]
mod double {
    use super::*;
    use std::{cell::RefCell, path::PathBuf};

    thread_local!(static NEXT: RefCell<Option<PathBuf>> = const { RefCell::new(None) });

    /// While it lives, this thread runs EVB Viewer Next with this `CODEX_HOME`.
    pub(crate) struct Next;

    impl Next {
        pub(crate) fn with_codex(home: &std::path::Path) -> Self {
            NEXT.set(Some(home.to_owned()));
            Self
        }
    }

    impl Drop for Next {
        fn drop(&mut self) {
            NEXT.set(None);
        }
    }

    pub(crate) fn is_next() -> bool {
        NEXT.with_borrow(Option::is_some)
    }

    pub(crate) fn is_registered() -> bool {
        NEXT.with_borrow(Clone::clone).is_some_and(|home| {
            let codex = Codex {
                program: PathBuf::new(),
                env: vec![("CODEX_HOME".into(), home.into())],
            };
            std::fs::read_to_string(codex.config_path()).is_ok_and(|config| has_entry(&config))
        })
    }
}
