//! The first native window can already be on screen while the store checks the
//! bytes a session will use. It owns no tabs, documents or checkpoints yet.
use super::*;
use futures::future::{Either, select};
use gpui::{AsyncApp, Global};

pub(super) struct Opening {
    pub handle: WindowHandle<ui::Root>,
    pub initial: Placement,
}

impl Global for Opening {}

/// A fast start goes straight to its workspace. On a slow one the same window
/// covers both the installed store inspection and the subsequent session claim.
pub(crate) async fn while_checking<T>(
    task: impl Future<Output = T> + Unpin,
    size: Option<(f32, f32)>,
    cx: &mut AsyncApp,
) -> T {
    if cx.update(|cx| !cx.windows().is_empty()) {
        return task.await;
    }
    let delay = cx
        .background_executor()
        .timer(ui::motion::LOADING_REVEAL_DELAY);
    let task = match select(task, delay).await {
        Either::Left((ready, _)) => return ready,
        Either::Right((_, task)) => task,
    };
    let opening = cx.update(|cx| {
        if !cx.windows().is_empty() {
            return None;
        }
        let frame = Frame::chosen(cx);
        let saved = cx.global::<Settings>().placement();
        let (display, bounds) = Placement::opening(saved, size, cx);
        let initial = Placement::initial(bounds, display, cx);
        let options = window_options(frame, display, bounds);
        let activate = !options.show;
        Some(cx.open_window(options, move |window, cx| {
            if activate {
                window.activate_window();
            }
            let handle = window.window_handle().downcast::<ui::Root>().unwrap();
            cx.set_global(Opening { handle, initial });
            window.on_window_should_close(cx, |_, cx| {
                crate::application::shutdown::quit(cx);
                false
            });
            let view = cx.new(|_| Checking::default());
            cx.new(|cx| ui::root(view, window, cx))
        }))
    });
    if let Some(opening) = opening
        && let Err(error) = opening.await
    {
        stderr_line!("evb-viewer-next: cannot show the opening window: {error}");
    }
    task.await
}

/// All restored windows chose placements of their own.
pub(crate) fn end_opening(cx: &mut App) {
    if cx.has_global::<Opening>() {
        let Opening { handle, .. } = cx.remove_global();
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    }
}

#[derive(Default)]
struct Checking {
    drag: Rc<chrome::DragState>,
}

impl Render for Checking {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = &cx.global::<Settings>().active;
        let theme = Theme::new(settings.dark);
        let scale = settings.scale();
        let text = settings.strings.text("common.loading").to_owned();
        let row = Frame::chosen(cx).drawn(window).then(|| {
            chrome::drag_area(
                div()
                    .id("opening-title")
                    .flex()
                    .justify_end()
                    .h(px(chrome::ROW))
                    .bg(theme.tab_bar),
                &self.drag,
            )
            .children(chrome::caption_controls(
                theme,
                &caption_labels(cx),
                |_, cx| crate::application::shutdown::quit(cx),
                window,
            ))
        });
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.canvas)
            .children(row)
            .child(
                div()
                    .id("checking-session")
                    .message(Voice::Status, text.clone())
                    .flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap(px(8. * scale))
                    .font_family(ui::FONT)
                    .text_size(px(tokens::FONT_SIZE_SM * scale))
                    .text_color(theme.text)
                    .child(ui::motion::icon(
                        "ph:circle-notch",
                        px(16. * scale),
                        theme.muted,
                    ))
                    .child(text),
            )
    }
}
