//! Repeat the toolkit teardown measurement with two real document windows.
//! Keep only weak window handles between phases so the observer cannot keep
//! the closed viewer, its textures or its share of the process pool alive.
use super::{Opened, Seed, WorkspaceWindow, session};
use futures::channel::oneshot;
use gpui::{AsyncApp, WindowHandle};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

type Reader = WindowHandle<WorkspaceWindow>;
const SETTLE: Duration = Duration::from_millis(1500);
const HOLD: Duration = Duration::from_secs(4);

async fn second_window(path: &Path, first: Reader, cx: &mut AsyncApp) -> Result<Reader, String> {
    let (mut options, readers) = cx.update(|cx| {
        let session = cx.global::<session::Session>();
        (session.options.clone(), session.readers.clone())
    });
    let path = path.to_owned();
    options.file = Some(path.clone());
    let opened = cx
        .background_executor()
        .spawn(async move { Opened::open(path, None, readers, None) })
        .await
        .map_err(|error| error.message)?;
    let (ready, done) = oneshot::channel();
    cx.update(|cx| super::open(options, vec![Seed::opened(Ok(opened))], Some(ready), cx));
    done.await.map_err(|_| "second reader did not open")?;
    cx.update(|cx| session::workspaces(cx))
        .into_iter()
        .find(|window| window.window_id() != first.window_id())
        .ok_or_else(|| "missing second reader".into())
}

fn snapshot(handle: Reader, cx: &mut AsyncApp) -> Result<Option<(u64, Value)>, String> {
    cx.update(|cx| {
        let workspace = handle.read(cx).map_err(|error| error.to_string())?;
        Ok(workspace
            .active_viewer()
            .and_then(|viewer| viewer.read(cx).settled_paint()))
    })
}

/// Wait for a page in every expected window and, after a close, a fresh
/// paint in the surviving window. Never sample an empty shell or a spinner.
async fn mark(
    phase: &str,
    cycle: u32,
    windows: &[Reader],
    after: u64,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    let start = Instant::now();
    let mut settled = None;
    loop {
        if start.elapsed() > Duration::from_secs(35) {
            return Err(format!("{phase} {cycle}: readers did not settle"));
        }
        let count = cx.update(|cx| cx.windows().len());
        let mut readers = Vec::new();
        for (index, &handle) in windows.iter().enumerate() {
            if let Some((frames, ledger)) = snapshot(handle, cx)?
                && (index != 0 || frames > after)
            {
                readers.push(json!({"frames": frames, "ledger": ledger}));
            }
        }
        if count != windows.len() || readers.len() != windows.len() {
            settled = None;
        } else if settled.get_or_insert_with(Instant::now).elapsed() >= SETTLE {
            record(
                json!({"event":"teardown", "phase":phase, "cycle":cycle,
                "windows":count, "readers":readers}),
                cx,
            );
            cx.background_executor().timer(HOLD).await;
            return Ok(());
        }
        cx.background_executor()
            .timer(Duration::from_millis(80))
            .await;
    }
}

fn record(line: Value, cx: &mut AsyncApp) {
    cx.update(|cx| {
        if let Some(log) = &cx.global::<session::Session>().viewer_log {
            log.record(line);
        }
    });
}

async fn check(path: PathBuf, cycles: u32, cx: &mut AsyncApp) -> Result<(), String> {
    let windows = cx.update(|cx| session::workspaces(cx));
    let &[first] = windows.as_slice() else {
        return Err("expected one initial reader".into());
    };
    mark("idle", 0, &[first], 0, cx).await?;
    for cycle in 1..=cycles {
        let second = second_window(&path, first, cx).await?;
        mark("open", cycle, &[first, second], 0, cx).await?;
        second
            .update(cx, |workspace, window, cx| {
                if !workspace.try_close(window, cx) {
                    return Err("second reader refused to close");
                }
                window.remove_window();
                Ok(())
            })
            .map_err(|error| error.to_string())??;
        let (before, _) = snapshot(first, cx)?.ok_or("first reader lost its page")?;
        first
            .update(cx, |_, window, _| window.refresh())
            .map_err(|error| error.to_string())?;
        mark("closed", cycle, &[first], before, cx).await?;
    }
    Ok(())
}

pub(crate) async fn run(path: PathBuf, cycles: u32, cx: &mut AsyncApp) {
    match check(path, cycles, cx).await {
        Ok(()) => record(json!({"event":"done"}), cx),
        Err(error) => {
            eprintln!("Reader teardown failed: {error}");
            record(json!({"event":"failed", "error":error}), cx);
        }
    }
    cx.update(|cx| cx.quit());
}
