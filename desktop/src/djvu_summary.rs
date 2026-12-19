//! M06's window for a DjVu file: page count and page sizes, read through a
//! view session. The PDF viewport replaces it for DjVu when it reads DjVu
//! tiles.
use crate::{djvu, engine};
use gpui::{
    Context, IntoElement, ParentElement, Render, SharedString, Styled, Window, div, prelude::*, rgb,
};
use std::{path::PathBuf, time::Duration};

/// How long the window waits for the engine to open a DjVu document.
const DJVU_OPEN_TIMEOUT: Duration = Duration::from_secs(60);

enum State {
    Reading,
    Read(engine::DjvuDocument),
    Failed(engine::Error),
}

pub struct DjvuSummary {
    file: PathBuf,
    state: State,
}

impl DjvuSummary {
    pub fn new(file: PathBuf, cx: &mut Context<Self>) -> Self {
        let path = file.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let opened = djvu::open(path, "window".into(), DJVU_OPEN_TIMEOUT)?;
                    opened.session.close()?;
                    Ok(opened.document)
                })
                .await;
            let _ = this.update(cx, |summary, cx| {
                summary.state = match result {
                    Ok(document) => State::Read(document),
                    Err(error) => State::Failed(error),
                };
                cx.notify();
            });
        })
        .detach();
        Self {
            file,
            state: State::Reading,
        }
    }

    fn lines(&self) -> Vec<SharedString> {
        let mut lines: Vec<SharedString> = vec![self.file.display().to_string().into()];
        match &self.state {
            State::Reading => lines.push("Reading page sizes…".into()),
            State::Failed(error) => lines.push(format!("Engine error {error}").into()),
            State::Read(document) => {
                lines.push(
                    format!(
                        "Pages: {} ({} DjVu)",
                        document.page_count, document.doc_type
                    )
                    .into(),
                );
                for (index, page) in document.pages.iter().enumerate() {
                    let number = index + 1;
                    lines.push(match page {
                        Some(page) => format!(
                            "Page {number}: {} × {} px at {} dpi",
                            page.width, page.height, page.dpi
                        )
                        .into(),
                        None => format!("Page {number}: its component cannot be read").into(),
                    });
                }
            }
        }
        lines
    }
}

impl Render for DjvuSummary {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("viewer")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_1()
            .p_4()
            .bg(rgb(0xffffff))
            .text_color(rgb(0x1f1f1f))
            .children(self.lines().into_iter().map(|line| div().child(line)))
    }
}
