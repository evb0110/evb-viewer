//! The one owner of messages a screen reader speaks by itself.
//!
//! macOS announces a node's value, Windows and Linux its name, so a message sets
//! both. The live setting is inherited: put a message on the element that only
//! draws its text, never on a box that also holds buttons.
use gpui::{Div, ElementId, Role, SharedString, Stateful, div, prelude::*};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Voice {
    /// Can be read at any time, but is never spoken: counters, progress, and text
    /// that another message already speaks.
    Quiet,
    /// Spoken when the reader pauses.
    Status,
    /// Spoken at once: something failed or needs an answer.
    Alert,
}

impl Voice {
    fn live(self) -> accesskit::Live {
        match self {
            Self::Quiet => accesskit::Live::Off,
            Self::Status => accesskit::Live::Polite,
            Self::Alert => accesskit::Live::Assertive,
        }
    }
}

pub trait Message {
    /// Speaks `text` when this element appears and whenever `text` changes.
    /// Linux does not notice a message that only stops being quiet: give the
    /// element a new id for that.
    fn message(self, voice: Voice, text: impl Into<SharedString>) -> Self;
}

impl Message for Stateful<Div> {
    fn message(self, voice: Voice, text: impl Into<SharedString>) -> Self {
        let text = text.into();
        self.role(match voice {
            Voice::Quiet | Voice::Status => Role::Status,
            Voice::Alert => Role::Alert,
        })
        // An empty line keeps its place in the layout, and speaks once it has a text.
        .when(!text.is_empty(), |el| {
            el.aria_label(text.clone()).aria_value(text)
        })
        .a11y_synthetic_children(move |tree| tree.parent_node().set_live(voice.live()))
    }
}

/// Progress can be queried at any time. Only the outcome is a message,
/// so a long document does not interrupt the reader once for every page.
pub fn progress(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    amount: Option<(f64, f64)>,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::ProgressIndicator)
        .aria_label(label)
        .when_some(amount, |bar, (done, total)| {
            bar.aria_min_numeric_value(0.)
                .aria_max_numeric_value(total)
                .aria_numeric_value(done)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Context, Render, TestAppContext, Window};

    struct Lines;

    impl Render for Lines {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .child(div().id("status").message(Voice::Status, "Saved"))
                .child(div().id("alert").message(Voice::Alert, "Failed"))
                .child(div().id("empty").message(Voice::Alert, ""))
        }
    }

    #[test]
    fn only_a_quiet_message_is_not_live() {
        assert_eq!(Voice::Quiet.live(), accesskit::Live::Off);
        assert_eq!(Voice::Status.live(), accesskit::Live::Polite);
        assert_eq!(Voice::Alert.live(), accesskit::Live::Assertive);
    }

    #[gpui::test]
    fn a_message_has_the_name_and_the_value_that_the_systems_announce(cx: &mut TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, _| Lines);
        cx.simulate_accessibility_activation();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let nodes = cx.update(|window, _| crate::ui::a11y_nodes(window));
        let line = |role: &str, text: Option<&str>| {
            nodes.values().any(|node| {
                let aria = &node["aria"];
                aria["role"] == role
                    && aria["label"].as_str() == text
                    && aria["value"].as_str() == text
            })
        };
        assert!(line("Status", Some("Saved")), "{nodes:?}");
        assert!(line("Alert", Some("Failed")), "{nodes:?}");
        assert!(line("Alert", None), "{nodes:?}");
    }

    /// A status line with its own role would be silent on every system.
    #[test]
    fn every_status_and_alert_uses_this_helper() {
        fn visit(dir: &std::path::Path, found: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    visit(&path, found);
                } else if path.extension().is_some_and(|ext| ext == "rs")
                    && !path.ends_with("shell/status.rs")
                {
                    for (index, line) in std::fs::read_to_string(&path).unwrap().lines().enumerate()
                    {
                        let raw_role = line
                            .split_once(".role(")
                            .and_then(|(_, rest)| rest.split_once(')'))
                            .is_some_and(|(arg, _)| {
                                arg.ends_with("::Status") || arg.ends_with("::Alert")
                            });
                        if raw_role
                            || line.contains("Role::Status")
                            || line.contains("Role::Alert")
                            || line.contains("A11y::Status")
                            || line.contains("A11y::Alert")
                        {
                            found.push(format!("{}:{}", path.display(), index + 1));
                        }
                    }
                }
            }
        }
        let mut found = Vec::new();
        visit(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut found,
        );
        assert!(found.is_empty(), "use status::Message instead: {found:#?}");
    }
}
