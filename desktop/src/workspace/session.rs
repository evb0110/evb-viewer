//! The one owner of the session across windows: the open documents, the checkpoint writer, recent
//! files, the start-up claim and restore, activation routing, and quit.
//!
//! Hooks for the release track's updater (section 13): `on_session_inspected` runs once the start-up
//! claim has decided what the session holds, with the number of documents it brought back. The clean
//! quit needs no hook of its own: `quit` closes every window only after its unsaved work is settled,
//! and the last window's close quits the application, which runs GPUI's `on_app_quit` handlers.
use super::{
    checkpoint::{self, Checkpoints, Claim, Stored},
    close::{Changes, Confirmations, Decision, Scope},
    document::{self, SharedDocument},
    recent::{ReadingView, Recent},
    window::{self, Seed, WorkspaceWindow},
};
use crate::{
    engine::Error,
    pilot_edit::PilotEdit,
    store::{Store, directory::DocumentDirectory},
    viewport::{Opened, Options},
};
use futures::channel::oneshot;
use gpui::{AnyWindowHandle, App, AsyncApp, Entity, Global, WeakEntity, WindowHandle};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs::File,
    io::Write as _,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Instant,
};

/// What the start-up claim found, for the updater's install admission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionInspected {
    pub documents: usize,
}

type Inspected = Box<dyn FnOnce(SessionInspected, &mut App)>;

enum Job {
    Write {
        window: String,
        stored: Box<Stored>,
        written: Option<oneshot::Sender<bool>>,
        tag: Option<&'static str>,
    },
    Remove {
        window: String,
        tag: &'static str,
    },
}

/// Checkpoint files are written in order on one thread. A window that closed is never written again:
/// its removal and the writer exclude each other.
struct Writer {
    sender: mpsc::Sender<Job>,
    closed: Arc<Mutex<HashSet<String>>>,
    checkpoints: Checkpoints,
}

impl Writer {
    fn start(checkpoints: Checkpoints) -> Self {
        let (sender, receiver) = mpsc::channel::<Job>();
        let closed = Arc::new(Mutex::new(HashSet::new()));
        let (store, shut) = (checkpoints.clone(), closed.clone());
        let _ = thread::Builder::new()
            .name("evb-checkpoints".into())
            .spawn(move || {
                for job in receiver {
                    let tag = match job {
                        Job::Write {
                            window,
                            stored,
                            written,
                            tag,
                        } => {
                            let closed = shut.lock().unwrap();
                            if closed.contains(&window) {
                                continue;
                            }
                            let result = store.write(&window, &stored);
                            if let Err(error) = &result {
                                eprintln!(
                                    "evb-viewer-next: cannot write a workspace checkpoint: {error}"
                                );
                            }
                            if let Some(written) = written {
                                let _ = written.send(result.is_ok());
                            }
                            if result.is_err() {
                                continue;
                            }
                            tag
                        }
                        Job::Remove { window, tag } => {
                            let _closed = shut.lock().unwrap();
                            if let Err(error) = store.remove(&window) {
                                eprintln!(
                                    "evb-viewer-next: cannot remove a workspace checkpoint: {error}"
                                );
                            }
                            Some(tag)
                        }
                    };
                    // Crash drills (BGK only): end the process the moment this write is durable.
                    if let Some(tag) = tag {
                        crate::store::drill::crash_at(&format!("workspace:{tag}"));
                    }
                }
            });
        Self {
            sender,
            closed,
            checkpoints,
        }
    }
}

/// Only a complete claim can certify an update. Window creation and
/// document opening finish separately, and either can fail.
struct Inspection {
    documents: usize,
    pending: BTreeSet<String>,
    windows_ready: bool,
}

/// One clock and file per diagnostic stream. Opening a second view must not truncate
/// the first view's events. Only the GPUI thread writes to these files.
pub(crate) struct Trace {
    file: File,
    started: Instant,
}

impl Trace {
    fn open(path: &Path) -> Option<Rc<Self>> {
        let file = File::create(path).ok()?;
        Some(Rc::new(Self {
            file,
            started: Instant::now(),
        }))
    }

    pub(crate) fn record(&self, mut line: Value) {
        line["t"] = json!((self.started.elapsed().as_secs_f64() * 1e5).round() / 100.0);
        let _ = writeln!(&self.file, "{line}");
    }
}

pub struct Session {
    writer: Option<Writer>,
    pub store: Option<Store>,
    profile: Option<PathBuf>,
    documents: Vec<WeakEntity<SharedDocument>>,
    pub readers: crate::viewport::Readers,
    next_key: u64,
    recent: Arc<Mutex<Recent>>,
    inspected: Option<SessionInspected>,
    inspection: Option<Inspection>,
    waiting: Vec<Inspected>,
    log: Option<Rc<Trace>>,
    pub(crate) viewer_log: Option<Rc<Trace>>,
    quitting: Option<Confirmations>,
    /// The window most recently in front: where activations open.
    front: Option<AnyWindowHandle>,
    pub options: Options,
    pub size: (f32, f32),
}

impl Global for Session {}

/// Installs the session. `profile` is `None` for diagnostic runs: nothing is checkpointed or recorded.
pub fn install(
    profile: Option<PathBuf>,
    store: Option<Store>,
    recent: Recent,
    options: Options,
    size: (f32, f32),
    cx: &mut App,
) {
    let writer = store
        .as_ref()
        .filter(|_| profile.is_some())
        .map(|store| Writer::start(Checkpoints::new(store.clone())));
    let workspace_path = (crate::version::product_name() == crate::version::NEXT_NAME)
        .then(|| std::env::var_os("EVB_NEXT_WORKSPACE_LOG"))
        .flatten()
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
    let log = workspace_path.as_deref().and_then(Trace::open);
    let viewer_log = match &options.log {
        Some(path) if workspace_path.as_ref() != Some(path) => Trace::open(path),
        _ => log.clone(),
    };
    cx.set_global(Session {
        writer,
        store,
        recent: Arc::new(Mutex::new(recent)),
        profile,
        documents: Vec::new(),
        readers: Default::default(),
        next_key: 0,
        inspected: None,
        inspection: None,
        waiting: Vec::new(),
        log,
        viewer_log,
        quitting: None,
        front: None,
        options,
        size,
    });
    super::actions::install(cx);
}

/// Calls `callback` once the start-up claim has inspected the session; at once when it already has.
pub fn on_session_inspected(
    callback: impl FnOnce(SessionInspected, &mut App) + 'static,
    cx: &mut App,
) {
    let session = cx.global_mut::<Session>();
    match session.inspected {
        Some(inspected) => cx.defer(move |cx| callback(inspected, cx)),
        None => session.waiting.push(Box::new(callback)),
    }
}

pub fn restored_tab(tab: &str, ok: bool, cx: &mut App) {
    let session = cx.global_mut::<Session>();
    if !ok {
        session.inspection = None;
        return;
    }
    if let Some(inspection) = &mut session.inspection {
        inspection.pending.remove(tab);
    }
    finish_inspection(cx);
}

fn finish_inspection(cx: &mut App) {
    let session = cx.global_mut::<Session>();
    if session
        .inspection
        .as_ref()
        .is_some_and(|inspection| inspection.windows_ready && inspection.pending.is_empty())
    {
        let count = session.inspection.take().unwrap().documents;
        inspected(count, cx);
    }
}

fn inspected(documents: usize, cx: &mut App) {
    let write = cx
        .global::<Session>()
        .store
        .as_ref()
        .and_then(|store| store.activation_write(documents));
    if let Some(write) = write {
        let task = cx.background_executor().spawn(async move { write() });
        cx.spawn(async move |cx| match task.await {
            Ok(()) => cx.update(|cx| publish_inspection(documents, cx)),
            Err(error) => eprintln!("evb-viewer-next: cannot confirm profile activation: {error}"),
        })
        .detach();
    } else {
        publish_inspection(documents, cx);
    }
}

fn publish_inspection(documents: usize, cx: &mut App) {
    let inspected = SessionInspected { documents };
    let session = cx.global_mut::<Session>();
    session.inspected = Some(inspected);
    let waiting = std::mem::take(&mut session.waiting);
    log(
        json!({"event": "session-inspected", "documents": documents}),
        cx,
    );
    for callback in waiting {
        callback(inspected, cx);
    }
}

pub fn log(line: Value, cx: &App) {
    if let Some(log) = &cx.global::<Session>().log {
        log.record(line);
    }
}

pub fn logging(cx: &App) -> bool {
    cx.global::<Session>().log.is_some()
}

pub fn next_key(cx: &mut App) -> u64 {
    let session = cx.global_mut::<Session>();
    session.next_key += 1;
    session.next_key
}

pub fn persists(cx: &App) -> bool {
    cx.global::<Session>().writer.is_some()
}

pub fn register(document: &Entity<SharedDocument>, cx: &mut App) {
    let weak = document.downgrade();
    cx.global_mut::<Session>().documents.push(weak);
}

pub fn forget(id: gpui::EntityId, cx: &mut App) {
    // The last view is detaching inside an update of this document. Match
    // its handle without borrowing the already leased document again.
    cx.global_mut::<Session>()
        .documents
        .retain(|weak| weak.entity_id() != id && weak.is_upgradable());
}

pub fn documents(cx: &App) -> impl Iterator<Item = Entity<SharedDocument>> + use<> {
    cx.global::<Session>()
        .documents
        .iter()
        .filter_map(WeakEntity::upgrade)
        .collect::<Vec<_>>()
        .into_iter()
}

/// Queues `stored` as `window`'s checkpoint. `tag` names a crash drill point.
pub fn checkpoint(
    window: &str,
    stored: Stored,
    tag: Option<&'static str>,
    written: Option<oneshot::Sender<bool>>,
    cx: &App,
) {
    if let Some(writer) = &cx.global::<Session>().writer {
        let _ = writer.sender.send(Job::Write {
            window: window.to_owned(),
            stored: Box::new(stored),
            written,
            tag,
        });
    }
}

/// A window closed for good: its checkpoint goes now, and no queued write brings it back
/// (`discardWorkspaceCheckpoint`).
pub fn retire_checkpoint(window: &str, cx: &App) {
    if let Some(writer) = &cx.global::<Session>().writer {
        let mut closed = writer.closed.lock().unwrap();
        closed.insert(window.to_owned());
        if let Err(error) = writer.checkpoints.remove(window) {
            eprintln!("evb-viewer-next: cannot remove a closed window's checkpoint: {error}");
        }
    }
}

/// As `retire_checkpoint`, in order after the writes already queued: the source of a move whose last tab
/// left. `tag` names a crash drill point.
pub fn retire_checkpoint_tagged(window: &str, tag: &'static str, cx: &App) {
    if let Some(writer) = &cx.global::<Session>().writer {
        writer.closed.lock().unwrap().insert(window.to_owned());
        let _ = writer.sender.send(Job::Remove {
            window: window.to_owned(),
            tag,
        });
    }
}

pub fn is_quitting(cx: &App) -> bool {
    cx.global::<Session>().quitting.is_some()
}

pub fn set_front(window: AnyWindowHandle, cx: &mut App) {
    cx.global_mut::<Session>().front = Some(window);
}

pub fn workspaces(cx: &App) -> Vec<WindowHandle<WorkspaceWindow>> {
    cx.windows()
        .into_iter()
        .filter_map(|w| w.downcast::<WorkspaceWindow>())
        .collect()
}

/// A restart may not skip a failed claim, a non-workspace window or a tab.
pub fn can_restart(cx: &App) -> bool {
    let session = cx.global::<Session>();
    let windows = workspaces(cx);
    session.inspected.is_some()
        && session.quitting.is_none()
        && !windows.is_empty()
        && windows.len() == cx.windows().len()
        && windows.iter().all(|window| {
            window
                .read(cx)
                .is_ok_and(|workspace| workspace.can_restart(cx))
        })
}

/// The window activations open into: the active one, else the last in front, else any.
pub fn front(cx: &App) -> Option<WindowHandle<WorkspaceWindow>> {
    let windows = workspaces(cx);
    cx.active_window()
        .and_then(|w| w.downcast::<WorkspaceWindow>())
        .or_else(|| {
            let front = cx.global::<Session>().front?;
            windows
                .iter()
                .copied()
                .find(|w| w.window_id() == front.window_id())
        })
        .or_else(|| windows.last().copied())
}

/// The recent-file list, newest first.
pub fn recent_files(cx: &App) -> Vec<(String, PathBuf)> {
    let recent = cx.global::<Session>().recent.lock().unwrap();
    recent
        .entries()
        .iter()
        .map(|entry| (entry.file_name.clone(), PathBuf::from(&entry.original_path)))
        .collect()
}

/// A document opened: it moves to the front of Recent. Diagnostic runs record nothing.
pub fn opened_file(path: &Path, cx: &mut App) {
    let session = cx.global::<Session>();
    if session.profile.is_none() {
        return;
    }
    let recent = session.recent.clone();
    let path = path.to_owned();
    cx.background_executor()
        .spawn(async move {
            let _ = recent.lock().unwrap().opened(&path);
        })
        .detach();
    cx.defer(crate::shell::menus);
}

pub fn clear_recent(cx: &mut App) {
    let recent = cx.global::<Session>().recent.clone();
    let _ = recent.lock().unwrap().clear();
    crate::shell::menus(cx);
}

/// Where the reader left `path`, with `rememberDocumentView` on.
pub fn reading_view(path: &Path, cx: &App) -> Option<ReadingView> {
    if !cx
        .global::<crate::shell::settings::Settings>()
        .active
        .remember_view
    {
        return None;
    }
    cx.global::<Session>().recent.lock().unwrap().view(path)
}

pub fn remember_view(path: &Path, view: ReadingView, cx: &App) {
    let session = cx.global::<Session>();
    if session.profile.is_none()
        || !cx
            .global::<crate::shell::settings::Settings>()
            .active
            .remember_view
    {
        return;
    }
    let recent = session.recent.clone();
    let path = path.to_owned();
    cx.background_executor()
        .spawn(async move {
            let _ = recent.lock().unwrap().remember(&path, view);
        })
        .detach();
}

/// Routes an opened document: a view that shows it already comes to the front (a duplicate focuses its
/// document), otherwise it opens in a tab of the window in front.
pub fn present(opened: Opened, cx: &mut App) {
    for handle in workspaces(cx) {
        let shown = handle
            .update(cx, |workspace, window, cx| {
                workspace.reveal(opened.grant(), window, cx)
            })
            .unwrap_or(false);
        if shown {
            return;
        }
    }
    match front(cx) {
        Some(handle) => {
            let _ = handle.update(cx, |workspace, window, cx| {
                workspace.open_document(opened, window, cx);
                window.activate_window();
            });
        }
        None => {
            let options = cx.global::<Session>().options.clone();
            window::open(options, vec![Seed::opened(Ok(opened))], None, cx);
        }
    }
}

/// Shows an open error in the window in front.
pub fn show_error(key: &'static str, path: Option<PathBuf>, cx: &mut App) {
    if let Some(handle) = front(cx) {
        let _ = handle.update(cx, |workspace, _, cx| workspace.open_error(key, path, cx));
    }
}

/// Obtain every answer before releasing any window. While a prompt is
/// visible another window can still change, so check every revision again.
pub fn quit(cx: &mut App) {
    if !is_quitting(cx) {
        cx.global_mut::<Session>().quitting = Some(Confirmations::default());
        cx.defer(continue_quit);
    }
}

pub fn confirm_quit(changes: &Changes, cx: &mut App) {
    if let Some(answers) = &mut cx.global_mut::<Session>().quitting {
        answers.record(changes);
        cx.defer(continue_quit);
    }
}

fn continue_quit(cx: &mut App) {
    let Some(answers) = cx.global_mut::<Session>().quitting.take() else {
        return;
    };
    let windows = workspaces(cx);
    for handle in &windows {
        let decision = handle.update(cx, |workspace, window, cx| {
            let decision = workspace.prepare_close(Scope::Quit, &answers, window, cx);
            if decision == Decision::Prompted {
                window.activate_window();
            }
            decision
        });
        match decision {
            Ok(Decision::Ready) => {}
            Ok(Decision::Prompted) => {
                cx.global_mut::<Session>().quitting = Some(answers);
                return;
            }
            Ok(Decision::Blocked) | Err(_) => return,
        }
    }
    for handle in windows {
        let _ = handle.update(cx, |workspace, window, cx| {
            workspace.finish_close(cx);
            window.remove_window();
        });
    }
    if cx.windows().is_empty() {
        cx.quit();
    }
}

pub fn cancel_quit(cx: &mut App) {
    cx.global_mut::<Session>().quitting = None;
}

/// A document directory reopened at start-up, its recovery run.
struct Recovered {
    edits: PilotEdit,
    notes: crate::pilot_edit::NoteDrafts,
    source: PathBuf,
}

struct Restore {
    claim: Claim,
    recovered: BTreeMap<String, Result<Recovered, String>>,
}

fn claim(checkpoints: &Checkpoints) -> std::io::Result<Restore> {
    let store = &checkpoints.store;
    let root = store.root();
    let found = checkpoints.read_all()?;
    let named: BTreeSet<String> = found
        .iter()
        .filter_map(|(_, read)| read.as_ref().ok()?.as_ref())
        .flat_map(|stored| stored.directories.values().cloned())
        .collect();
    let unshown = checkpoints.unshown(&named);
    let claim = checkpoint::plan(
        found,
        &|dir| checkpoint::holds_unsaved_work(root, dir),
        unshown,
    );
    let mut recovered = BTreeMap::new();
    for stored in &claim.windows {
        for tab in &stored.workspace.tabs {
            let Some(directory) = stored.directories.get(&tab.tab_id) else {
                continue;
            };
            if recovered.contains_key(directory) || !checkpoint::holds_unsaved_work(root, directory)
            {
                continue;
            }
            let reopened = DocumentDirectory::open(store, directory)
                .map_err(|error| error.to_string())
                .and_then(|document| {
                    let state = document.state();
                    if state.damaged {
                        return Err("the working copy is missing or cut short".into());
                    }
                    let source = state
                        .destination
                        .clone()
                        .map(PathBuf::from)
                        .or_else(|| tab.source_ref.clone().map(PathBuf::from))
                        .ok_or("no destination")?;
                    let (mut edits, mut notes) =
                        PilotEdit::recover(source.clone(), store, document, &tab.tab_id)?;
                    // An orphan directory may have been offered under a fresh tab id.
                    let owners = claim
                        .windows
                        .iter()
                        .flat_map(|window| &window.directories)
                        .filter(|(_, found)| *found == directory)
                        .map(|(id, _)| id)
                        .collect::<Vec<_>>();
                    if notes.len() == 1 && !owners.iter().any(|id| notes.contains_key(*id)) {
                        let (_, draft) = notes.pop_first().unwrap();
                        notes.insert(tab.tab_id.clone(), draft);
                    }
                    let view = edits
                        .working()
                        .map_or(source.clone(), |lease| lease.path.clone());
                    let sizes = crate::engine::read_page_sizes(&view).ok();
                    if notes.values().any(|draft| {
                        draft.page == 0
                            || sizes
                                .as_ref()
                                .is_none_or(|pages| draft.page > pages.pages.len())
                    }) {
                        return Err("Cannot locate the draft in the recovered document".into());
                    }
                    edits.regenerate_previews(|index| {
                        let page = sizes.as_ref()?.pages.get(index as usize)?;
                        Some(crate::layout::PageBox {
                            view_box: [
                                page.x_points,
                                page.y_points,
                                page.x_points + page.width_points,
                                page.y_points + page.height_points,
                            ],
                            rotation: crate::layout::quarter(page.rotation),
                            user_unit: page.user_unit,
                        })
                    });
                    Ok(Recovered {
                        edits,
                        notes,
                        source,
                    })
                });
            recovered.insert(directory.clone(), reopened);
        }
    }
    Ok(Restore { claim, recovered })
}

/// Opens the start-up windows: the claimed session, then the first activation into the window in
/// front. Without a profile (diagnostic runs) only `initial` opens.
pub async fn start(options: Options, initial: Option<Result<Opened, Error>>, cx: &mut AsyncApp) {
    let checkpoints = cx.update(|cx| {
        cx.global::<Session>()
            .writer
            .as_ref()
            .map(|writer| writer.checkpoints.clone())
    });
    let mut restored = 0;
    if let Some(checkpoints) = checkpoints {
        let task = cx
            .background_executor()
            .spawn(async move { claim(&checkpoints).map(|restore| (restore, checkpoints)) });
        match task.await {
            Ok((restore, checkpoints)) => {
                let windows = cx.update(|cx| restore_windows(restore, &checkpoints, &options, cx));
                let expected = windows.len();
                for mapped in windows {
                    if mapped.await.is_ok() {
                        restored += 1;
                    }
                }
                cx.update(|cx| {
                    if restored != expected {
                        cx.global_mut::<Session>().inspection = None;
                    } else if let Some(inspection) = &mut cx.global_mut::<Session>().inspection {
                        inspection.windows_ready = true;
                    }
                    finish_inspection(cx);
                });
            }
            Err(error) => {
                eprintln!("evb-viewer-next: the previous session cannot be read: {error}");
                cx.update(|cx| {
                    log(
                        json!({"event": "claim-failed", "error": error.to_string()}),
                        cx,
                    )
                });
            }
        }
    } else if cx.update(|cx| cx.global::<Session>().profile.is_none()) {
        cx.update(|cx| inspected(0, cx));
    }
    match initial {
        Some(Ok(opened)) if restored > 0 => cx.update(|cx| present(opened, cx)),
        Some(Err(error)) if restored > 0 => {
            cx.update(|cx| {
                log(
                    json!({"event": "open-failed", "error": error.to_string()}),
                    cx,
                );
                show_error("errors.file.open", None, cx)
            });
        }
        initial if restored == 0 => {
            let (ready, done) = oneshot::channel();
            cx.update(|cx| {
                window::open(
                    options,
                    vec![initial.map_or_else(Seed::blank, Seed::opened)],
                    Some(ready),
                    cx,
                )
            });
            let _ = done.await;
        }
        _ => {}
    }
}

fn restore_windows(
    restore: Restore,
    checkpoints: &Checkpoints,
    options: &Options,
    cx: &mut App,
) -> Vec<oneshot::Receiver<()>> {
    let Restore { claim, recovered } = restore;
    let mut shared: BTreeMap<String, Entity<SharedDocument>> = BTreeMap::new();
    let mut lost = BTreeSet::new();
    for (directory, result) in recovered {
        match result {
            Ok(recovered) => {
                let document =
                    document::recovered(recovered.source, recovered.edits, recovered.notes, cx);
                shared.insert(directory, document);
            }
            Err(error) => {
                log(
                    json!({"event": "working-copy-lost", "directory": directory, "error": error}),
                    cx,
                );
                lost.insert(directory);
            }
        }
    }
    let mut windows = Vec::with_capacity(claim.windows.len());
    let mut durable = true;
    if lost.is_empty() && claim.unreadable.is_empty() {
        cx.global_mut::<Session>().inspection = Some(Inspection {
            documents: claim.documents(),
            pending: claim
                .windows
                .iter()
                .flat_map(|stored| &stored.workspace.tabs)
                .filter(|tab| tab.has_document())
                .map(|tab| tab.tab_id.clone())
                .collect(),
            windows_ready: false,
        });
    }
    for stored in claim.windows {
        let seeds = window::seeds(&stored, &shared, &lost, cx);
        log(
            json!({"event": "restore-window", "tabs": seeds.len(),
            "notReopened": stored.workspace.not_reopened.as_ref().map_or(0, Vec::len)}),
            cx,
        );
        // The window's own checkpoint, marked restoring, is durable before the claimed ones go.
        let id = super::model::new_id("window");
        let mut marked = stored.clone();
        marked.workspace.restoring = true;
        if let Err(error) = checkpoints.write(&id, &marked) {
            durable = false;
            eprintln!("evb-viewer-next: cannot write a restored window's checkpoint: {error}");
        }
        windows.push(window::open_restored(
            options.clone(),
            id,
            stored,
            seeds,
            cx,
        ));
    }
    if !durable {
        // Do not consume the last durable copy if any replacement failed.
        cx.global_mut::<Session>().inspection = None;
        return windows;
    }
    for owner in claim.taken {
        if let Err(error) = checkpoints.remove(&owner) {
            eprintln!("evb-viewer-next: cannot remove a claimed checkpoint: {error}");
        }
    }
    windows
}
