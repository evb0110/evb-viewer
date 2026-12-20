//! Progress can be queried at any time. Only the outcome is a live region,
//! so a long document does not interrupt the reader once for every page.
use gpui::{Div, ElementId, Role, SharedString, Stateful, div, prelude::*};

pub fn outcome(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    warning: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(if warning { Role::Alert } else { Role::Status })
        .aria_label(label)
        .a11y_synthetic_children(|tree| tree.parent_node().set_live(accesskit::Live::Polite))
}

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
