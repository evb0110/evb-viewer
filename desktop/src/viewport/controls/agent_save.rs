//! The question before a Save of the Assistant that would take pages out of the file: the Assistant
//! removed them since the last Save. It only asks. The bridge runs the command after a Yes, with its
//! guards, and anything else that ends the dialog is a No.
use super::{Panel, Viewer};
use crate::shell::settings::Settings;
use futures::channel::oneshot;
use gpui::{App, Context, Window};
use serde_json::json;

const SAVE: usize = 1;

pub(super) struct AgentSaveDialog {
    pages: usize,
    yes: oneshot::Sender<()>,
}

impl AgentSaveDialog {
    /// The title, the text and the two answers, the safe one first.
    pub(super) fn copy(&self, cx: &App) -> (String, String, Vec<String>) {
        let strings = &cx.global::<Settings>().active.strings;
        let text = |key| strings.text(key).to_owned();
        (
            text("errors.save.assistantRemovedTitle"),
            strings.count("errors.save.assistantRemovedDescription", self.pages),
            vec![text("common.cancel"), text("status.saveChanges")],
        )
    }
}

/// Held by whoever waits for the answer. Dropped, it closes the question.
#[derive(Debug)]
pub struct AgentSaveAnswer {
    yes: oneshot::Receiver<()>,
    _asking: oneshot::Sender<()>,
}

impl AgentSaveAnswer {
    /// `None` while the question is open.
    pub fn get(&mut self) -> Option<bool> {
        match self.yes.try_recv() {
            Ok(None) => None,
            Ok(Some(())) => Some(true),
            Err(oneshot::Canceled) => Some(false),
        }
    }
}

impl Viewer {
    /// Asks whether the Assistant may save over the file without the `pages` pages it removed.
    pub(crate) fn ask_agent_save(
        &mut self,
        pages: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<AgentSaveAnswer, String> {
        if self.controls.dialog.is_some() {
            return Err(
                "Another dialog is open in this tab. Nothing was saved. Retry after the user closes it."
                    .into(),
            );
        }
        let (yes, answered) = oneshot::channel();
        let (asking, abandoned) = oneshot::channel::<()>();
        self.record(json!({"event": "assistant-save-question", "pages": pages}));
        let dialog = AgentSaveDialog { pages, yes };
        self.show_panel(Panel::AgentSave(dialog), window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let _ = abandoned.await;
            let _ = this.update_in(cx, |viewer, window, cx| {
                if viewer.controls.dialog.as_ref().is_some_and(|dialog| {
                    matches!(&dialog.panel, Panel::AgentSave(question) if question.yes.is_canceled())
                }) {
                    viewer.dismiss(window, cx);
                }
            });
        })
        .detach();
        Ok(AgentSaveAnswer {
            yes: answered,
            _asking: asking,
        })
    }

    pub(super) fn agent_save_row(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if index != SAVE {
            return self.dismiss(window, cx);
        }
        if let Some(dialog) = self.controls.dialog.take() {
            window.focus(&dialog.previous, cx);
            if let Panel::AgentSave(question) = dialog.panel {
                self.record(json!({"event": "assistant-save-accepted"}));
                let _ = question.yes.send(());
            }
        }
        cx.notify();
    }
}
