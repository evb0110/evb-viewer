//! One owner for desktop activation, from process startup through the last
//! window. The OS can send URLs before GPUI's launch callback. A batch keeps
//! invocation order among ready items and skips past slow probes after 1.5 s.
pub(crate) mod ahead;
#[cfg(target_os = "macos")]
mod dock;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) mod frame_log;
pub mod grant;
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) mod graphics;
mod instance;
pub(crate) mod online;
pub(crate) mod shutdown;
pub(crate) mod startup;
pub(crate) mod update;
pub(crate) use instance::Instance;

use crate::{
    engine::Error,
    field,
    jobs::files::{self, volume},
    output::pdf_copy::Written,
    shell::settings::Settings,
    store::witness,
    viewport::{Opened, Options, Readers},
    workspace::session,
};
use futures::{
    FutureExt as _, StreamExt,
    channel::{mpsc, oneshot},
};
use gpui::{App, Global};
use grant::Grant;
use std::{
    collections::VecDeque,
    ffi::OsString,
    io::Read as _,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Mutex,
    time::Duration,
};

// Queue up to Stable's 256-file open batch cap while bounding concurrent OS probes.
const MAX_FILES: usize = 256;
const MAX_PROBES: usize = 16;
const PARALLEL: usize = 4;
/// An open that takes longer than this lets the next one begin beside it, so a drive that does not answer
/// holds no other file up. So many can take long at once.
const LONG_OPEN: Duration = Duration::from_secs(2);
const MAX_LONG: usize = 16;
const FIRST_BATCH_BUDGET: Duration = Duration::from_millis(1500);

/// Only the process that claimed this Next profile can leave a crash marker.
/// A panic hook must not borrow GPUI state or copy error details to disk.
const PANIC_FILE: &str = ".last-panic";
static PANIC_MARKER: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

pub(super) fn record_panic() {
    if let Some(marker) = PANIC_MARKER.get() {
        let _ = std::fs::File::create_new(marker);
    }
    // Our own fault, not the graphics driver's.
    #[cfg(windows)]
    graphics::settled();
}

pub(crate) fn take_panic(profile: &Path) -> bool {
    std::fs::remove_file(profile.join(PANIC_FILE)).is_ok()
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(crate) enum Activation {
    Open(#[serde(with = "instance::files")] Vec<PathBuf>),
    /// Files for the Combine list.
    Combine {
        #[serde(with = "instance::files")]
        combine: Vec<PathBuf>,
    },
    OverLimit {
        attempted: u32,
    },
    #[serde(skip)]
    Reopen,
    #[serde(skip)]
    Handoff(instance::handoff::Request),
    #[serde(skip)]
    Forwarded(Box<Activation>, std::sync::mpsc::Sender<bool>),
}

fn file_url(value: &str) -> Option<PathBuf> {
    let url = url::Url::parse(value).ok()?;
    if url.scheme() != "file"
        // A host is a network share, which only Windows opens as a path.
        || (cfg!(not(windows)) && url.host_str().is_some())
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    url.to_file_path().ok().filter(|path| path.is_absolute())
}

/// Resolve relative paths in the launching process, before any forwarding.
/// In particular, do not trim a name or reinterpret a value as an option.
pub fn argument(value: OsString, cwd: &Path) -> PathBuf {
    if let Some(text) = value.to_str()
        && text
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case("file:"))
    {
        return file_url(text).unwrap_or_default();
    }
    if value.is_empty() {
        return PathBuf::new();
    }
    cwd.join(value)
}

/// Preserve the first spelling and order and count the whole distinct batch.
fn distinct(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = std::collections::HashSet::new();
    paths
        .into_iter()
        .filter(|path| seen.insert(path.clone()))
        .collect()
}

/// Explicit window and pane destination for a queued file open (e.g. Split -> Open File).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OpenTarget {
    pub(crate) window: crate::workspace::window::WorkspaceHandle,
    pub(crate) pane: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    Ordinary,
    Recent,
    External,
}

#[derive(PartialEq)]
pub(crate) struct PictureSelection {
    pub first: u64,
    pub tab: std::cell::RefCell<Option<String>>,
}

struct Request<G, T> {
    id: u64,
    path: PathBuf,
    started: bool,
    skippable: bool,
    /// First request of a selection that may consist entirely of pictures.
    pictures: Option<Rc<PictureSelection>>,
    /// Opens in another tab, even when the one in front is empty.
    new_tab: bool,
    /// Explicit destination window and pane when initiated from a pane action.
    target: Option<OpenTarget>,
    /// Arrived from outside the app (OS file open or second process): raise the notice window
    /// on failure and pause the failure toast while that window stays inactive.
    external: bool,
    recent: bool,
    /// The `content-v2` fact of a file this app just wrote. Another file under its name is not opened.
    written: Option<String>,
    grant: Option<G>,
    /// The probe found it on a disk of this computer (`volume::is_local`).
    is_local: bool,
    result: Option<T>,
}

struct Queue<G, T> {
    next: u64,
    // Cancellation retires delivery immediately. Count any still-running
    // probes until they take long, and reader jobs until their worker actually returns.
    probing: usize,
    /// The probes that take long and count no more: their drive may never answer.
    long_probes: Vec<u64>,
    active: usize,
    /// Those of `active` that take long.
    long: Vec<u64>,
    /// Those of `active` on a disk of this computer.
    local: Vec<u64>,
    items: VecDeque<Request<G, T>>,
}

impl<G, T> Default for Queue<G, T> {
    fn default() -> Self {
        Self {
            next: 0,
            probing: 0,
            long_probes: Vec::new(),
            active: 0,
            long: Vec::new(),
            local: Vec::new(),
            items: VecDeque::new(),
        }
    }
}

impl<G, T> Queue<G, T> {
    fn single_file(&self) -> Option<&std::ffi::OsStr> {
        if self.items.len() != 1 {
            return None;
        }
        self.items.front()?.path.file_name()
    }

    #[cfg(test)]
    fn enqueue(&mut self, paths: Vec<PathBuf>) -> Result<u64, usize> {
        self.enqueue_with(paths, None, false, None, Origin::Ordinary)
    }

    fn enqueue_with(
        &mut self,
        paths: Vec<PathBuf>,
        target: Option<OpenTarget>,
        new_tab: bool,
        written: Option<String>,
        origin: Origin,
    ) -> Result<u64, usize> {
        let mut paths = distinct(paths);
        let mut duplicates = Vec::new();
        paths.retain(|path| {
            if let Some(index) = self.items.iter().position(|p| {
                p.path == *path
                    && p.target == target
                    && p.new_tab == new_tab
                    && p.written == written
            }) {
                if origin != Origin::Ordinary {
                    duplicates.push(index);
                }
                return false;
            }
            true
        });
        let attempted = self.items.len() + paths.len();
        if attempted > MAX_FILES {
            return Err(attempted);
        }
        // A rejected batch must not change the focus policy of an earlier request.
        for index in duplicates {
            self.items[index].external |= origin == Origin::External;
            self.items[index].recent |= origin == Origin::Recent;
        }
        // Keep a selection together until the normal, bounded probes have identified
        // unfamiliar names. A document or a failed probe releases it to ordinary opening.
        let pictures = (target.is_none()
            && paths.len() > 1
            && paths
                .iter()
                .all(|path| ending(path).is_none_or(crate::pilot_edit::combine::image_format)))
        .then(|| {
            Rc::new(PictureSelection {
                first: self.next + 1,
                tab: Default::default(),
            })
        });
        for path in paths {
            self.next += 1;
            self.items.push_back(Request {
                id: self.next,
                path,
                started: false,
                skippable: false,
                pictures: pictures.clone(),
                new_tab,
                target: target.clone(),
                external: origin == Origin::External,
                recent: origin == Origin::Recent,
                written: written.clone(),
                grant: None,
                is_local: false,
                result: None,
            });
        }
        Ok(self.next)
    }

    fn start_probes(&mut self) -> Vec<(u64, PathBuf)> {
        self.items
            .iter_mut()
            .filter(|r| !r.started)
            .take(MAX_PROBES.saturating_sub(self.probing))
            .map(|request| {
                request.started = true;
                self.probing += 1;
                (request.id, request.path.clone())
            })
            .collect()
    }

    fn written(&self, id: u64) -> Option<String> {
        self.items.iter().find(|r| r.id == id)?.written.clone()
    }

    /// The probe `id` still runs after `LONG_OPEN`.
    fn probe_takes_long(&mut self, id: u64) {
        self.probing -= 1;
        self.long_probes.push(id);
    }

    fn probed(&mut self, id: u64, grant: G) {
        match self.long_probes.iter().position(|long| *long == id) {
            Some(place) => drop(self.long_probes.swap_remove(place)),
            None => self.probing -= 1,
        }
        if let Some(request) = self.items.iter_mut().find(|r| r.id == id) {
            request.grant = Some(grant);
        }
    }

    /// The probe `id` found its file on a disk of this computer.
    fn found_local(&mut self, id: u64) {
        if let Some(request) = self.items.iter_mut().find(|r| r.id == id) {
            request.is_local = true;
        }
    }

    /// Whether a file on this computer gets a reader although every place is taken: drives that do not answer can
    /// have them all, and they never have this one. No more than `PARALLEL` local ones run then.
    fn spares_one(&self) -> bool {
        self.local.len() < PARALLEL && self.local.iter().all(|id| self.long.contains(id))
    }

    fn start(&mut self) -> Vec<(u64, G)> {
        // An opened document awaiting ordered delivery still owns a reader.
        let held = self.items.iter().filter(|r| r.result.is_some()).count();
        let occupied = self.active - self.long.len().min(MAX_LONG) + held;
        let (mut free, mut spared) = (PARALLEL.saturating_sub(occupied), self.spares_one());
        let mut jobs = Vec::new();
        for item in &mut self.items {
            if item.pictures.is_some()
                || item.grant.is_none()
                || (free == 0 && !(spared && item.is_local))
            {
                continue;
            }
            free = free.saturating_sub(1);
            if item.is_local {
                spared = false;
                self.local.push(item.id);
            }
            jobs.extend(item.grant.take().map(|grant| (item.id, grant)));
        }
        self.active += jobs.len();
        jobs
    }

    /// The next result to present: its path, the result, whether it takes a new tab, its target
    /// pane, and whether it came from an external activation.
    fn ready(&mut self) -> Option<(PathBuf, T, bool, Option<OpenTarget>, bool)> {
        let index = self
            .items
            .iter()
            .position(|r| !r.skippable || r.result.is_some())?;
        let result = self.items[index].result.take()?;
        let request = self.items.remove(index)?;
        Some((
            request.path,
            result,
            request.new_tab,
            request.target,
            request.external,
        ))
    }

    fn expire(&mut self, through: u64) {
        for item in &mut self.items {
            if item.id <= through {
                item.skippable = true;
            }
        }
    }

    /// The open `id` still runs after `LONG_OPEN`.
    fn takes_long(&mut self, id: u64) {
        self.long.push(id);
    }

    fn complete(&mut self, id: u64, result: T) {
        self.active -= 1;
        self.long.retain(|long| *long != id);
        self.local.retain(|local| *local != id);
        if let Some(request) = self.items.iter_mut().find(|r| r.id == id) {
            request.result = Some(result);
        }
    }
}

/// Why a file did not open, with its grant where it can open through a working copy: that finds its open tab
/// without another question to the drive.
pub(crate) struct Refused {
    pub(crate) error: Error,
    /// Boxed, as it goes with every open.
    pub(crate) grant: Option<Box<Grant>>,
}

impl Refused {
    fn new(error: Error, grant: Grant) -> Self {
        let grant = crate::pilot_edit::opens_prepared(&error.code).then(|| Box::new(grant));
        Self { error, grant }
    }
}

/// `open_granted` for the queue. Whatever asks the drive is done here, in the time and place of this file alone.
pub(crate) fn open_queued(
    grant: Result<Grant, Error>,
    readers: Readers,
    recent: Option<std::sync::Arc<[crate::workspace::recent::Entry]>>,
) -> Result<Opened, Refused> {
    let grant = grant.map_err(|error| Refused { error, grant: None })?;
    open_granted(grant.clone(), readers, recent).map_err(|error| Refused::new(error, grant))
}

impl<T> Queue<Result<Grant, Error>, T> {
    fn identified(&mut self, id: u64, result: Result<Grant, Error>) {
        if !matches!(&result, Err(error) if error.code == "image")
            && let Some(group) = self
                .items
                .iter()
                .find(|r| r.id == id)
                .and_then(|r| r.pictures.clone())
        {
            for request in &mut self.items {
                if request.pictures.as_ref() == Some(&group) {
                    request.pictures = None;
                }
            }
        }
        self.probed(id, result);
    }

    fn ready_pictures(&self) -> Option<Rc<PictureSelection>> {
        self.items.iter().find_map(|item| {
            let group = item.pictures.as_ref()?;
            // After the batch deadline, each ready subset can go to the same list.
            if item.skippable {
                return item.grant.is_some().then(|| group.clone());
            }
            (item.id == group.first
                && self
                    .items
                    .iter()
                    .filter(|r| r.pictures.as_ref() == Some(group))
                    .all(|r| r.grant.is_some()))
            .then(|| group.clone())
        })
    }

    fn take_pictures(&mut self, group: &Rc<PictureSelection>) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        self.items.retain(|item| {
            if item.pictures.as_ref() == Some(group) && item.grant.is_some() {
                paths.push(item.path.clone());
                return false;
            }
            true
        });
        paths
    }
}
struct Workspace {
    queue: Queue<Result<Grant, Error>, Result<Opened, Refused>>,
    initial_frame: Option<oneshot::Sender<()>>,
    presenting: bool,
    ahead: ahead::Ahead,
    pending_views: Rc<()>,
    #[cfg(test)]
    probe_tracker: std::sync::Arc<(std::sync::Mutex<ProbeState>, std::sync::Condvar)>,
}
impl Global for Workspace {}

#[cfg(test)]
#[derive(Default)]
struct ProbeState {
    in_flight: usize,
    completed: u64,
}

#[cfg(test)]
struct ProbeGuard(std::sync::Arc<(std::sync::Mutex<ProbeState>, std::sync::Condvar)>);

#[cfg(test)]
impl Drop for ProbeGuard {
    fn drop(&mut self) {
        let (lock, cv) = &*self.0;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        state.in_flight = state.in_flight.saturating_sub(1);
        state.completed += 1;
        cv.notify_all();
    }
}

#[cfg(test)]
pub(crate) fn probe_seq_for_test(cx: &App) -> u64 {
    cx.global::<Workspace>()
        .probe_tracker
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .completed
}

#[cfg(test)]
pub(crate) fn wait_probe_for_test(cx: &App, seen: &mut u64, deadline: std::time::Instant) -> bool {
    let tracker = cx.global::<Workspace>().probe_tracker.clone();
    let (lock, cv) = &*tracker;
    let state = lock.lock().unwrap_or_else(|e| e.into_inner());
    if state.completed > *seen {
        *seen = state.completed;
        return true;
    }
    if state.in_flight == 0 {
        drop(state);
        std::thread::yield_now();
        return std::time::Instant::now() < deadline;
    }
    let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()) else {
        return false;
    };
    let (state, _) = cv
        .wait_timeout_while(state, remaining, |s| {
            s.completed == *seen && s.in_flight > 0
        })
        .unwrap_or_else(|e| e.into_inner());
    let progressed = state.completed > *seen || state.in_flight == 0;
    *seen = state.completed;
    progressed
}

#[cfg(test)]
pub(crate) fn queued_for_test(cx: &App) -> Vec<PathBuf> {
    let queue = &cx.global::<Workspace>().queue;
    assert!(
        queue.items.iter().all(|request| !request.started),
        "a queue-only workspace test started a filesystem probe"
    );
    queue.items.iter().map(|item| item.path.clone()).collect()
}

/// Release the reserved probe slots and let this test present real open results.
#[cfg(test)]
pub(crate) fn present_for_test(cx: &mut App) {
    let workspace = cx.global_mut::<Workspace>();
    workspace.queue.probing = 0;
    workspace.presenting = false;
    pump(cx);
}

/// The opens of `files` end with these errors, in this order.
#[cfg(test)]
pub(crate) fn refuse_for_test(files: &[(PathBuf, &str)], cx: &mut App) {
    let queue = &mut cx.global_mut::<Workspace>().queue;
    queue.probing = 0;
    let paths = files.iter().map(|(path, _)| path.clone()).collect();
    queue.enqueue(paths).unwrap();
    for (id, path) in queue.start_probes() {
        queue.probed(id, Grant::acquire(path));
    }
    for ((id, grant), (_, code)) in queue.start().into_iter().zip(files) {
        let refused = Refused::new(Error::new(code, "refused"), grant.unwrap());
        queue.complete(id, Err(refused));
    }
}

#[cfg(test)]
pub(crate) fn install_test_workspace(cx: &mut App) {
    cx.set_global(Workspace {
        // These tests inspect submitted paths. Occupy the probe slots so a
        // filesystem thread cannot wake GPUI's single-threaded test scheduler.
        queue: Queue {
            probing: MAX_PROBES,
            ..Queue::default()
        },
        initial_frame: None,
        presenting: true,
        ahead: Default::default(),
        pending_views: Default::default(),
        #[cfg(test)]
        probe_tracker: Default::default(),
    });
}

pub fn pending(cx: &App) -> usize {
    let workspace = cx.global::<Workspace>();
    workspace.queue.items.len() + Rc::weak_count(&workspace.pending_views)
}

/// Each lookup or incoming view counts until it finishes or Cancel retires the batch.
pub(crate) fn pending_view(cx: &App) -> std::rc::Weak<()> {
    Rc::downgrade(&cx.global::<Workspace>().pending_views)
}

pub(crate) fn pending_recent(path: &Path, cx: &App) -> Option<u64> {
    cx.global::<Workspace>()
        .queue
        .items
        .iter()
        .find(|item| item.recent && item.path == path)
        .map(|item| item.id)
}

pub fn pending_file(cx: &App) -> Option<&std::ffi::OsStr> {
    cx.global::<Workspace>().queue.single_file()
}

/// The files still being read for their first view, which no tab names yet: each with its target and
/// whether it takes a tab of its own. An image is left out, since it opens as a new document, and a path
/// that is not Unicode, since no file opens by one.
pub(crate) fn unpresented(cx: &App) -> Vec<(PathBuf, Option<OpenTarget>, bool)> {
    let Some(workspace) = cx.try_global::<Workspace>() else {
        return Vec::new();
    };
    let items = workspace.queue.items.iter();
    items
        .filter(|item| {
            item.path.to_str().is_some() && !crate::pilot_edit::combine::is_image(&item.path)
        })
        .map(|item| (item.path.clone(), item.target.clone(), item.new_tab))
        .collect()
}

pub fn cancel(cx: &mut App) {
    let workspace = cx.global_mut::<Workspace>();
    workspace.queue.items.clear();
    workspace.pending_views = Rc::default();
    workspace.ahead.drop_file();
    cx.refresh_windows();
}

/// W21: on macOS, closing the last window leaves the app running so the Dock
/// icon and menu bar remain responsive; diagnostic runs and explicit Quit still exit.
fn should_quit_when_last_window_closes(diagnostic: bool, quitting: bool) -> bool {
    !cfg!(target_os = "macos") || diagnostic || quitting
}

fn report_limit(attempted: usize, external: bool, cx: &mut App) {
    let text = cx
        .global::<Settings>()
        .active
        .strings
        .count("errors.file.openLimit", attempted)
        .replace("{limit}", &MAX_FILES.to_string());
    session::with_front_window(cx, move |cx| {
        if external {
            session::add_external_notice(text, cx);
        } else {
            session::add_notice(text, cx);
        }
    });
}

#[cfg(test)]
pub(crate) fn queued_requests_for_test(cx: &App) -> Vec<(PathBuf, bool, Option<OpenTarget>)> {
    let queue = &cx.global::<Workspace>().queue;
    assert!(
        queue.items.iter().all(|request| !request.started),
        "a queue-only workspace test started a filesystem probe"
    );
    queue
        .items
        .iter()
        .map(|item| (item.path.clone(), item.new_tab, item.target.clone()))
        .collect()
}

/// Opens a recent file. With `new_tab` its tab appears only once there is a document for it: a file
/// that cannot open leaves the tabs as they are.
pub(crate) fn submit_recent(path: PathBuf, new_tab: bool, cx: &mut App) {
    submit_with(vec![path], None, new_tab, None, Origin::Recent, cx);
}

/// Opens a PDF this app just wrote in a new tab of `target`, unless another file has its name by then.
pub(crate) fn submit_written(target: OpenTarget, written: Written, cx: &mut App) {
    let Written { path, content, .. } = written;
    submit_with(
        vec![path],
        Some(target),
        true,
        Some(content),
        Origin::Ordinary,
        cx,
    );
}

pub fn submit(paths: Vec<PathBuf>, cx: &mut App) {
    submit_with(paths, None, false, None, Origin::Ordinary, cx);
}

/// Adds files to the Combine list, where the user puts them in order and starts it. Each process that
/// Explorer starts for a selected picture ends here, so the list grows with them.
fn submit_to_combine(paths: Vec<PathBuf>, cx: &mut App) -> bool {
    update::set_empty_start(false, cx);
    update::interrupt_install(cx);
    if update::sealed(cx) {
        crate::app_log::info(&format!(
            "combine activation refused: update handoff already committed ({} file(s))",
            paths.len()
        ));
        return false;
    }
    let paths = distinct(paths);
    if paths.len() > MAX_FILES {
        report_limit(paths.len(), true, cx);
        return true;
    }
    session::combine(paths, cx);
    true
}

/// Submits files to open inside a specific window and pane, preserving the destination even if
/// focus moves while files are probed or opened asynchronously.
pub(crate) fn submit_in_pane(paths: Vec<PathBuf>, target: OpenTarget, cx: &mut App) {
    if paths.is_empty() {
        return;
    }
    submit_with(paths, Some(target), false, None, Origin::Ordinary, cx);
}

/// None when the app is leaving. An over-limit notice handles the activation
/// but does not count as delivery for an import from another app.
fn submit_with(
    paths: Vec<PathBuf>,
    target: Option<OpenTarget>,
    new_tab: bool,
    written: Option<String>,
    origin: Origin,
    cx: &mut App,
) -> Option<bool> {
    if paths.is_empty() {
        session::reopen(cx);
        return Some(true);
    }
    // An activation which arrives during revalidation wins over an update.
    // Do not acknowledge a forwarded open only to quit before presenting it.
    update::set_empty_start(false, cx);
    update::interrupt_install(cx);
    if update::sealed(cx) {
        crate::app_log::info(&format!(
            "activation refused: update handoff already committed ({} file(s))",
            paths.len()
        ));
        return None;
    }
    let workspace = cx.global_mut::<Workspace>();
    workspace.ahead.opening(&paths);
    let last = match workspace
        .queue
        .enqueue_with(paths, target, new_tab, written, origin)
    {
        Ok(last) => last,
        Err(attempted) => {
            cx.defer(move |cx| report_limit(attempted, origin == Origin::External, cx));
            return Some(false);
        }
    };
    let deadline = cx.background_executor().timer(FIRST_BATCH_BUDGET);
    cx.spawn(async move |cx| {
        deadline.await;
        cx.update(|cx| {
            let queue = &mut cx.global_mut::<Workspace>().queue;
            if queue.items.iter().any(|item| item.id <= last) {
                queue.expire(last);
                pump(cx);
            }
        });
    })
    .detach();
    pump(cx);
    Some(true)
}

/// The document ending of a name, in lower case. Only this check ignores trailing quotes and
/// whitespace. The path used for grants, history and opening must retain every character of the
/// user's name.
pub(crate) fn ending(path: &Path) -> Option<&'static str> {
    let ending = path
        .extension()?
        .to_str()?
        .trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '\u{feff}'));
    crate::pilot_edit::combine::COMBINABLE
        .into_iter()
        .find(|known| ending.eq_ignore_ascii_case(known))
}

/// What a file opens as, named by its usual ending: what its name says, or, when the name says
/// nothing the app knows, what its first bytes are. Mail and archives hand out such names.
pub(crate) fn format(path: &Path) -> Option<&'static str> {
    ending(path).or_else(|| {
        // Opening a pipe would wait for a writer.
        if !std::fs::metadata(path).ok()?.is_file() {
            return None;
        }
        read_format(&std::fs::File::open(path).ok()?).ok()?
    })
}

fn read_format(file: &std::fs::File) -> std::io::Result<Option<&'static str>> {
    let mut head = Vec::new();
    file.take(1024).read_to_end(&mut head)?;
    Ok(signature(&head))
}

fn signature(head: &[u8]) -> Option<&'static str> {
    let starts = |magic: &[u8]| head.starts_with(magic);
    if starts(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if starts(b"\xff\xd8\xff") {
        Some("jpg")
    } else if [b"II*\0", b"MM\0*", b"II+\0", b"MM\0+"]
        .iter()
        .any(|magic| starts(*magic))
    {
        Some("tif")
    } else if starts(b"AT&TFORM") && matches!(head.get(12..16), Some(b"DJVU" | b"DJVM")) {
        Some("djvu")
    } else if head.windows(5).any(|bytes| bytes == b"%PDF-") {
        // Readers take the header anywhere in the first kilobyte.
        Some("pdf")
    } else {
        None
    }
}

fn probe(path: PathBuf) -> Result<Grant, Error> {
    let grant = Grant::acquire(path)?;
    if grant.format.is_none() {
        return Err(Error::new("file-type", "Unsupported document type"));
    }
    // M18: an image opens as a new PDF of its pages (`openCombinedInputPaths`).
    if grant
        .format
        .is_some_and(crate::pilot_edit::combine::image_format)
    {
        return Err(Error::new("image", "An image opens as a new PDF"));
    }
    Ok(grant)
}

/// Whether the file at `path` has the bytes `written`. Only other bytes prove another file.
fn check_written(path: &Path, written: &str) -> Result<(), Error> {
    match witness::read_once(path, witness::content_of_file) {
        Ok(Some((content, _))) if content == written => Ok(()),
        Ok(Some(_)) => Err(Error::new("replaced", "Another file has the name by now")),
        Ok(None) => Err(unverified("The file keeps changing")),
        Err(error) => Err(unverified(error)),
    }
}

fn unverified(why: impl std::fmt::Display) -> Error {
    Error::new("unverified", why)
}

/// `probe` for a file this app wrote with the bytes `written`. The grant then keeps to that file.
fn probe_written(path: PathBuf, written: &str) -> Result<Grant, Error> {
    let grant = probe(path).map_err(unverified)?;
    check_written(&grant.path, written)?;
    grant.recheck().map_err(unverified)?;
    Ok(grant.just_written(written))
}

/// Why `grant` did not open. The PDF this app wrote is whole and has no password, so it never needs the
/// working copy, which would open whatever has the name by now.
fn refused(grant: &Grant, error: Error) -> Error {
    let Some(written) = grant.written() else {
        return error;
    };
    if !crate::pilot_edit::opens_prepared(&error.code) && grant.recheck().is_ok() {
        return error;
    }
    check_written(&grant.path, written).map_or_else(|other| other, |()| unverified(error))
}

/// Opens a file for its first view, whether it was clicked or only pointed at. Its page is read at once,
/// as laying it out takes the UI a few frames.
fn open_granted(
    grant: Grant,
    readers: Readers,
    recent: Option<std::sync::Arc<[crate::workspace::recent::Entry]>>,
) -> Result<Opened, Error> {
    let opened = Opened::from_grant(grant.clone(), None, readers, None)
        .map_err(|error| classify_open_error(&grant.path, refused(&grant, error)))?;
    opened.prepare_first_page(recent.as_deref().unwrap_or_default());
    Ok(opened)
}

fn classify_open_error(path: &Path, mut error: Error) -> Error {
    if matches!(error.code.as_str(), "replaced" | "unverified") {
        return error;
    }
    let code = crate::shell::catalog::file_code(&error);
    if code != error.code {
        error.code = code.to_owned();
        return error;
    }
    if online::is_online_only_engine_error(path, &error.code, &error.message) {
        error.code = "online-only".into();
    }
    error
}

/// The file name and Retry travel with the key. Never translate engine prose.
pub(crate) fn open_error_key(code: &str, path: Option<&Path>) -> &'static str {
    match code {
        "not-found" => "errors.file.openNotFound",
        "recent-missing" => "errors.recent.notFoundDescription",
        "permission-denied" => "errors.file.openPermissionDenied",
        "file-type" | "invalid-source" => "errors.file.unsupportedFileType",
        "replaced" => "errors.file.replacedAfterExtract",
        "unverified" => "errors.file.extractedUnchecked",
        "revision" | "stale-revision" => "errors.file.changedWhileOpening",
        "empty-pdf" => "errors.file.emptyPdf",
        "no-pages" => "errors.file.noPages",
        "invalid-djvu" => "errors.file.invalidDjvu",
        "not-djvu-html" => "errors.file.notDjvuHtml",
        "not-djvu-pdf" => "errors.file.notDjvuPdf",
        "not-djvu-zip" => "errors.file.notDjvuZip",
        "not-djvu-empty" => "errors.file.notDjvuEmpty",
        "not-djvu" => "errors.file.notDjvu",
        "component" => "errors.file.djvuComponentsRequired",
        "djvu-raster-limit" => "errors.file.djvuRasterLimit",
        "too-large" => "errors.file.tooLargeToOpen",
        "native-failure" | "invalid-request" | "djvu" if path.is_some_and(crate::djvu::is_djvu) => {
            "errors.file.invalidDjvu"
        }
        "native-failure" | "invalid-request" | "validation" | "corrupt-xref" => {
            "errors.file.invalid"
        }
        _ => crate::shell::catalog::file_key(code).unwrap_or("errors.file.open"),
    }
}

/// A PDF without a first page fails the geometry request just like a broken
/// page tree. Only the structure job distinguishes those two refusals.
pub(crate) fn pdf_open_error(path: &Path, error: Error) -> Error {
    if error.code == "invalid-request"
        && let Ok(scratch) = crate::engine::Scratch::create()
        && let Err(reason) = crate::engine::run(
            &[path],
            &scratch,
            serde_json::json!({"kind":"pdf-structure","options":{"kind":"page-count"}}),
        )
        && reason.code == "no-pages"
    {
        return reason;
    }
    error
}

fn pump(cx: &mut App) {
    // A filesystem can block opening a handle indefinitely. Keep these
    // bounded probes off GPUI's executor and out of the four reader slots.
    for (id, path) in cx.global_mut::<Workspace>().queue.start_probes() {
        let recent = session::recent_entries(cx)
            .iter()
            .any(|entry| Path::new(&entry.original_path) == path);
        let written = cx.global::<Workspace>().queue.written(id);
        #[cfg(test)]
        let probe_guard = {
            let tracker = cx.global::<Workspace>().probe_tracker.clone();
            tracker
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .in_flight += 1;
            ProbeGuard(tracker)
        };
        let task = files::run(path.clone(), cx.background_executor(), move || {
            #[cfg(test)]
            let _probe_guard = probe_guard;
            let grant = match written {
                Some(written) => probe_written(path.clone(), &written),
                None => probe(path.clone()),
            };
            let is_local = (grant.as_ref()).is_ok_and(|grant| volume::is_local(&grant.path));
            let missing = recent
                && matches!(&grant, Err(error) if error.code == "not-found")
                && (crate::workspace::recent::is_gone(&path)
                    || (crate::workspace::recent::is_missing(&path)
                        && !path.starts_with("/run/user")
                        && std::fs::symlink_metadata(&path)
                            .is_err_and(|error| crate::store::fsio::is_missing(&error))
                        && path
                            .parent()
                            .is_some_and(|dir| std::fs::read_dir(dir).is_ok())));
            (grant, is_local, missing)
        });
        cx.spawn(async move |cx| {
            let mut task = task.fuse();
            let mut long = cx.background_executor().timer(LONG_OPEN).fuse();
            let result = loop {
                futures::select_biased! {
                    result = task => break result,
                    () = long => cx.update(|cx| {
                        cx.global_mut::<Workspace>().queue.probe_takes_long(id);
                        pump(cx);
                    }),
                }
            };
            cx.update(|cx| {
                let (mut grant, is_local, missing) = result;
                let queue = &mut cx.global_mut::<Workspace>().queue;
                if is_local {
                    queue.found_local(id);
                }
                if missing
                    && queue.items.iter().any(|r| r.id == id && r.recent)
                    && let Err(error) = &mut grant
                {
                    error.code = "recent-missing".into();
                }
                queue.identified(id, grant);
                pump(cx);
            });
        })
        .detach();
    }
    let tasks = cx.global_mut::<Workspace>().queue.start();
    let readers = cx.global::<session::Session>().readers.clone();
    for (id, grant) in tasks {
        let (readers, recent) = (readers.clone(), session::reading_views(cx));
        let place = grant.as_ref().map(|grant| grant.path.clone());
        let place = place.unwrap_or_default();
        let task = files::run(place, cx.background_executor(), move || {
            open_queued(grant, readers, recent)
        });
        cx.spawn(async move |cx| {
            let mut task = task.fuse();
            let mut long = cx.background_executor().timer(LONG_OPEN).fuse();
            let result = loop {
                futures::select_biased! {
                    result = task => break result,
                    () = long => cx.update(|cx| {
                        cx.global_mut::<Workspace>().queue.takes_long(id);
                        pump(cx);
                    }),
                }
            };
            cx.update(|cx| {
                cx.global_mut::<Workspace>().queue.complete(id, result);
                pump(cx);
            });
        })
        .detach();
    }
    cx.refresh_windows();
    let workspace = cx.global_mut::<Workspace>();
    if workspace.presenting {
        if (workspace.queue.ready_pictures().is_some()
            || workspace
                .queue
                .items
                .front()
                .is_some_and(|r| r.skippable || r.result.is_some()))
            && let Some(ready) = workspace.initial_frame.take()
        {
            let _ = ready.send(());
        }
        return;
    }
    while let Some(group) = cx.global::<Workspace>().queue.ready_pictures() {
        let workspace = cx.global_mut::<Workspace>();
        let paths = workspace.queue.take_pictures(&group);
        for path in &paths {
            workspace.ahead.settled(path);
        }
        session::combine_input(session::CombineInput::Picked(group, paths), cx);
    }
    let workspace = cx.global_mut::<Workspace>();
    if let Some((path, result, new_tab, target, external)) = workspace.queue.ready() {
        workspace.presenting = true;
        workspace.ahead.settled(&path);
        // Present before the next draw: the request has already left the queue.
        cx.defer(move |cx| {
            match result {
                Ok(opened) => session::present_in(opened, new_tab, target, cx),
                // M18: a protected or damaged PDF opens through its working copy.
                Err(Refused { error, grant }) if crate::pilot_edit::opens_prepared(&error.code) => {
                    session::open_prepared_in(path, grant.as_deref(), new_tab, target, cx)
                }
                Err(Refused { error, .. }) if error.code == "image" => {
                    session::open_image_in(path, target, external, cx)
                }
                Err(Refused { error, .. }) => {
                    if error.code == "recent-missing" {
                        session::remove_recent(path.clone(), cx);
                    }
                    crate::app_log::error(&format!(
                        "cannot open {}: [{}] {}",
                        path.display(),
                        error.code,
                        error.message
                    ));
                    session::show_error_with_reason(
                        open_error_key(&error.code, Some(&path)),
                        Some(path),
                        Some(format!("[{}] {}", error.code, error.message)),
                        target,
                        external,
                        cx,
                    )
                }
            }
            cx.global_mut::<Workspace>().presenting = false;
            pump(cx);
        });
    }
}

/// The profile folder by the name Electron uses, which can lead through links.
pub(crate) fn profile_spelling() -> std::io::Result<PathBuf> {
    let config = dirs::config_dir()
        .filter(|dir| dir.is_absolute())
        .ok_or_else(|| std::io::Error::other("missing configuration folder"))?;
    Ok(config.join(crate::version::product_name()))
}

/// One per-user location for the instance lock, settings and native store.
/// Users move it to another disk with a link, and Electron follows that.
pub fn profile_root() -> std::io::Result<PathBuf> {
    crate::store::fsio::resolve_linked_directory(profile_spelling()?)
}

/// Where a session keeps state: in the profile it claimed, or, for a diagnostic one, in a private
/// folder of this process. A later start sweeps that folder with the job scratch.
pub(crate) fn state_root(profile: Option<&Path>) -> std::io::Result<PathBuf> {
    static OWN: Mutex<Option<PathBuf>> = Mutex::new(None);
    if let Some(profile) = profile {
        return Ok(profile.to_path_buf());
    }
    let mut own = OWN.lock().unwrap_or_else(|poison| poison.into_inner());
    if let Some(path) = &*own {
        return Ok(path.clone());
    }
    let scratch = crate::jobs::scratch::OwnedScratch::create(&crate::jobs::root())?;
    let path = scratch.path().to_path_buf();
    scratch.retain();
    Ok(own.insert(path).clone())
}

#[cfg(target_os = "macos")]
fn match_stable_font_smoothing() {
    use objc2_foundation::{
        NSArgumentDomain, NSMutableCopying, NSNumber, NSUserDefaults, ns_string,
    };

    // gpui_platform_apple 0.3.0 caches this CFNumber on the first glyph. Match
    // Stable's antialiased text without thickening light glyphs on dark surfaces.
    // The argument domain takes precedence over user defaults and lives only in this process.
    let defaults = NSUserDefaults::standardUserDefaults();
    // SAFETY: Foundation exports the name of the argument domain as a constant.
    let domain = unsafe { NSArgumentDomain };
    let arguments = defaults.volatileDomainForName(domain).mutableCopy();
    arguments.insert(ns_string!("AppleFontSmoothing"), &NSNumber::new_i32(0));
    // SAFETY: The copy retains the original types and adds a string key with a numeric value.
    unsafe { defaults.setVolatileDomain_forName(&arguments, domain) };
}

/// Keeps the computer awake while a long job runs, as Stable does. The supervisor starts off the UI
/// thread, so it is awaited. The screen may still turn off.
pub(crate) fn stay_awake_for_jobs(
    ready: impl Future<Output = Option<crate::jobs::Supervisor>> + 'static,
    cx: &App,
) {
    cx.spawn(async move |cx| {
        let Some(supervisor) = ready.await else {
            return;
        };
        let mut changes = supervisor.sleep_changes();
        let mut inhibitor = None;
        while changes.next().await.is_some() {
            if supervisor.prevents_idle_sleep() {
                // The task owns its result, including the guard. Dropping it cancels
                // a late acquisition or releases its guard; no job waits on the OS.
                inhibitor.get_or_insert_with(|| {
                    cx.update(|cx| cx.prevent_idle_sleep(crate::version::product_name()))
                });
            } else {
                inhibitor = None;
            }
        }
    })
    .detach();
}

/// Handles an external activation (double-click, Combine, Dock reopen). Limit notices raise the
/// front window at once; file requests wait until they settle so an already-open file raises only
/// its own window, and a failed open raises the window showing its error.
pub(crate) fn handle_activation(event: Activation, cx: &mut App) -> bool {
    if let Activation::Open(files) | Activation::Combine { combine: files } = &event
        && !files.is_empty()
    {
        if shutdown::leaving() == Some(true) || session::quit_ended(cx) {
            return false;
        }
        if session::is_quitting(cx) {
            session::cancel_quit(cx);
            session::call_off_close(None, cx);
        }
    }
    let paths = match event {
        Activation::Forwarded(request, reply) => {
            // Another process can keep the request through restart. An OS URL has no sender
            // to take it back, so it still interrupts a cancellable install in submit_with.
            let accepted = update::accepting(cx) && handle_activation(*request, cx);
            let _ = reply.send(accepted);
            return accepted;
        }
        Activation::Open(paths) => paths,
        Activation::Combine { combine } => return submit_to_combine(combine, cx),
        Activation::OverLimit { attempted } => {
            update::set_empty_start(false, cx);
            report_limit(attempted as usize, true, cx);
            return true;
        }
        Activation::Reopen => Vec::new(),
        Activation::Handoff(request) => return request.admit(cx).is_ok(),
    };
    let requested = !paths.is_empty();
    submit_with(paths, None, false, None, Origin::External, cx).is_some() && requested
}

pub fn run(
    mut options: Options,
    window_size: Option<(f32, f32)>,
    mut paths: Vec<PathBuf>,
    unknown_switches: Vec<String>,
    combine: bool,
    reader_teardown: Option<u32>,
) -> Result<(), startup::Failure> {
    // Explorer can start as many processes as there are selected pictures while this one starts.
    let (tx, mut rx) = mpsc::unbounded();
    // The M07 pilot is a measurement child too: it never claims the user's profile.
    let diagnostic = options.pilot
        || options.log.is_some()
        || options.edits.is_some()
        || !options.script.is_empty();
    let mut profile = None;
    let mut owner = None;
    if !diagnostic {
        paths = distinct(paths);
        let dir = profile_root()?;
        let instance = match instance::Instance::claim(&dir, &paths, combine, tx.clone()) {
            Ok(Some(instance)) => instance,
            Ok(None) => return Ok(()),
            Err(error) if combine => {
                stderr_line!("evb-viewer-next: {error}");
                return startup::not_added(&dir, paths.len()).map_err(|_| error.into());
            }
            Err(error) => return Err(error.into()),
        };
        let _ = PANIC_MARKER.set(dir.join(PANIC_FILE));
        crate::app_log::init_default();
        profile = Some(dir);
        owner = Some(instance);
    }
    // Only now is there a log: an app started from the desktop has no console.
    for name in unknown_switches {
        stderr_line!("evb-viewer-next: unknown option {name}");
    }
    // Before anything reads this profile, so that the first window shows what moved here.
    let takes_over_next = crate::version::Identity::THIS_BUILD == crate::version::Identity::Stable;
    let installed_profile = owner.as_ref().and_then(|owner| owner.installed_profile());
    let mut chosen = installed_profile.map(crate::store::installed::Chosen::find);
    if let Some(profile) = &profile {
        crate::store::kept_notices::begin(profile);
    }
    // Before the first step on a file of the user, which is one of the takeover below.
    if matches!(chosen, Some(Ok(_))) {
        crate::store::Store::begin_name_locks()?;
    }
    let (next_import, next_exports) = match (installed_profile, &mut chosen) {
        (Some(profile), Some(Ok(chosen))) if takes_over_next => {
            crate::store::installed::next::run(profile, chosen)
        }
        // Without a store the start ends below, and says why.
        _ => Default::default(),
    };
    let startup = owner
        .as_ref()
        .and_then(|owner| owner.startup(next_import.ready));
    let takeover_receipt = next_import.takeover_receipt;
    let next_import = next_import.notice;
    let stable_import = profile
        .as_deref()
        .map(crate::stable_import::run_sync_default);
    let settings = Settings::load(profile.as_deref());
    crate::crash_report::obey(settings.active.error_reports);
    let crash_reports = profile.as_deref().and_then(crate::crash_report::start);
    crate::ledger::resources::set_start_mode(settings.active.performance_mode);
    let failure = |error| startup::Failure(error, settings.active.strings.clone());
    let is_installed = installed_profile.is_some();
    // Before anything else that can end the start: it keeps unsaved work from an older version.
    let chosen = chosen.transpose().map_err(failure)?;
    let (first_place, inspect) =
        crate::store::Store::for_session(owner, chosen).map_err(failure)?;
    let recent = crate::workspace::recent::Recent::load(profile.as_deref(), is_installed)
        .map_err(failure)?;
    let updates = match update::start(profile.clone(), &settings) {
        Some(evb_desktop::updates::Launch::YieldToInstaller) => {
            let _store = inspect();
            #[cfg(windows)]
            startup::installing_notice(_store, &settings.active.strings);
            return Ok(());
        }
        Some(evb_desktop::updates::Launch::StillInstalling) => {
            let _store = inspect();
            #[cfg(target_os = "linux")]
            startup::still_installing(&settings.active.strings);
            return Ok(());
        }
        Some(evb_desktop::updates::Launch::Run(updates)) => Some(updates),
        None => None,
    };
    #[cfg(target_os = "macos")]
    if let Some(log) = &options.log
        && let Err(error) = frame_log::start(log)
    {
        stderr_line!("evb-viewer-next: cannot write the frame log: {error}");
    }
    #[cfg(target_os = "macos")]
    match_stable_font_smoothing();
    #[cfg(windows)]
    let driver_failed = graphics::prepare(profile.as_deref(), &settings.active.strings);
    let app = gpui_platform::application().with_assets(crate::ui::Assets);
    let reopen = tx.clone();
    app.on_open_urls(move |urls| {
        let paths = urls.iter().filter_map(|url| file_url(url)).collect();
        let _ = tx.unbounded_send(Activation::Open(paths));
    });
    app.on_reopen(move |_| {
        let _ = reopen.unbounded_send(Activation::Reopen);
    });
    let start = move |store: Option<crate::store::Store>,
                      close: Rc<std::cell::Cell<bool>>,
                      cx: &mut App| {
        let store_root = store.as_ref().map(|store| store.root().to_owned());
        if let Some(updates) = updates {
            update::install(updates, cx);
        }
        // M14: windows, tabs, checkpoints and restore. Diagnostic runs keep no session.
        session::install(profile, store, recent, options.clone(), window_size, cx);
        let mut replacements = crate::store::publication::replacements();
        cx.spawn(async move |cx| {
            while let Some((path, before)) = replacements.next().await {
                cx.update(|cx| crate::workspace::document::replaced(&path, &before, cx));
            }
        })
        .detach();
        session::start_memory_pressure_watcher(cx);
        if diagnostic {
            session::log_folders(cx);
        }
        if let Some(import_outcome) = stable_import {
            session::set_stable_import(import_outcome, cx);
        }
        let folders_read = next_import.and_then(|notice| session::set_next_import(notice, cx));
        session::set_next_exports(next_exports, cx);
        shutdown::install(cx);
        crate::default_app::install(!diagnostic, takeover_receipt.as_deref(), cx);
        if takes_over_next && let Some((profile, root)) = session::profile(cx).zip(store_root) {
            update::after_next_import(cx, move |cx| {
                let (send, mut notices) = mpsc::unbounded();
                cx.background_executor()
                    .spawn(async move {
                        crate::store::installed::next::completion(
                            &profile,
                            &root,
                            folders_read,
                            |notice| {
                                let _ = send.unbounded_send(notice);
                            },
                        )
                        .await;
                    })
                    .detach();
                cx.spawn(async move |cx| {
                    while let Some(notice) = notices.next().await {
                        cx.update(|cx| session::tell_about_next_app(notice, cx));
                    }
                })
                .detach();
            });
        }
        stay_awake_for_jobs(crate::jobs::when_started(), cx);
        // The first use sweeps what a session that crashed left in job scratch. The previews of
        // protected PDFs that older versions stored go too.
        if !diagnostic {
            let profile = session::profile(cx);
            cx.background_executor()
                .spawn({
                    let executor = cx.background_executor().clone();
                    async move {
                        let jobs = crate::jobs::app();
                        if let Ok(root) = crate::preview_cache::cache_root(profile.as_deref()) {
                            crate::preview_cache::remove_other_versions(&root);
                        }
                        if let Ok(jobs) = jobs {
                            crate::jobs::keep_swept(jobs, executor).await;
                        }
                    }
                })
                .detach();
        }
        update::observe_session(cx);
        crate::shell::install(cx);
        crate::assistant::runtime::install(
            (!diagnostic).then(profile_root).and_then(Result::ok),
            diagnostic,
            cx,
        );
        // Xwayland can miss a redraw during mapping if an initial open fails
        // quickly and there are no tiles to follow. Resolve that first item
        // before presentation, within the same budget as any stalled batch.
        let (ready, first) = oneshot::channel();
        let no_file_argument = paths.is_empty();
        let to_combine = if combine && !diagnostic {
            std::mem::take(&mut paths)
        } else {
            Vec::new()
        };
        let wait = !diagnostic && !paths.is_empty() && paths.len() <= MAX_FILES;
        cx.set_global(Workspace {
            queue: Queue::default(),
            initial_frame: wait.then_some(ready),
            presenting: true,
            ahead: Default::default(),
            pending_views: Default::default(),
            #[cfg(test)]
            probe_tracker: Default::default(),
        });
        cx.on_window_closed(move |cx, _| {
            if cx.windows().is_empty() && !session::quit_ended(cx) {
                if should_quit_when_last_window_closes(diagnostic, session::is_quitting(cx)) {
                    shutdown::quit(cx);
                } else {
                    crate::shell::menus(cx);
                }
            } else {
                crate::shell::menus(cx);
            }
        })
        .detach();
        if wait {
            submit(std::mem::take(&mut paths), cx);
        } else if diagnostic && !paths.is_empty() {
            options.file = Some(paths.remove(0));
        }
        let initial = options.file.clone().map(|path| {
            let edits = options.edits.clone();
            let readers = cx.global::<session::Session>().readers.clone();
            files::run(path.clone(), cx.background_executor(), move || {
                Opened::open(path.clone(), edits, readers, None).map_err(|error| Refused {
                    grant: Grant::acquire(path).ok().map(Box::new),
                    error,
                })
            })
        });
        cx.spawn(async move |cx| {
            let initial = if wait {
                let _ = first.await;
                cx.update(|cx| cx.global_mut::<Workspace>().queue.ready())
                    .map(|(path, result, _, _, _)| {
                        options.file = Some(path);
                        result
                    })
            } else if let Some(task) = initial {
                Some(task.await)
            } else {
                None
            };
            let empty_start = session::start(options, initial, cx).await;
            if !diagnostic
                && crate::store::drill::fault() == Some("panic-after-start")
                && cx.update(session::preserve).await
            {
                panic!("panic-after-start");
            }
            cx.update(|cx| {
                #[cfg(windows)]
                graphics::watch(driver_failed, cx);
                if let Some(waiting) = crash_reports {
                    crate::crash_report::watch(waiting, cx);
                }
                cx.global_mut::<Workspace>().presenting = false;
                pump(cx);
            });
            if let Some(cycles) = reader_teardown {
                crate::workspace::window::teardown::run(paths.remove(0), cycles, cx).await;
                return;
            }
            if !paths.is_empty() {
                cx.update(|cx| submit(paths, cx));
            }
            if !to_combine.is_empty() {
                cx.update(|cx| submit_to_combine(to_combine, cx));
            }
            // File associations can arrive before the startup window exists.
            let mut empty_start = no_file_argument && empty_start;
            cx.update(|cx| {
                while let Ok(event) = rx.try_recv() {
                    if handle_activation(event, cx) {
                        empty_start = false;
                        close.set(false);
                    }
                }
                if close.get() {
                    session::quit(cx);
                }
                if let Some(startup) = startup {
                    update::activation_ready(startup, cx);
                }
                if empty_start {
                    update::set_empty_start(true, cx);
                    cx.refresh_windows();
                }
            });
            while let Some(event) = rx.next().await {
                cx.update(|cx| handle_activation(event, cx));
            }
        })
        .detach();
    };
    app.run(move |cx| {
        #[cfg(target_os = "macos")]
        dock::refresh();
        if crate::version::is_packaged() {
            // The installer's shortcuts carry the same ID, so a pinned icon
            // and the running window share one taskbar button.
            cx.set_app_identity(
                crate::version::Identity::THIS_BUILD.bundle_id(),
                crate::version::product_name(),
            );
        }
        field::install(cx);
        cx.set_global(settings);
        crate::ui::install(cx);
        Settings::follow_text_size(cx);
        crate::ui::motion::follow_system(cx);
        crate::ui::contrast::follow_system(cx);
        let close = Rc::new(std::cell::Cell::new(false));
        if !is_installed {
            return start(inspect(), close, cx);
        }
        let work = cx.background_executor().spawn(async move { inspect() });
        if std::env::var_os("EVB_RESTORE_BACKGROUND").as_deref() != Some(std::ffi::OsStr::new("1"))
        {
            crate::workspace::window::show_if_slow(
                first_place,
                window_size,
                FIRST_BATCH_BUDGET,
                close.clone(),
                cx,
            );
        }
        cx.spawn(async move |cx| {
            let store = work.await;
            cx.update(|cx| start(store, close, cx));
        })
        .detach();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn q85_config_links_are_resolved_before_claiming_the_product_profile() {
        use crate::store::fsio;
        use std::{fs, os::unix::fs::symlink};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let real = root.join("real");
        let alias = root.join("alias");
        fs::create_dir(&real).unwrap();
        symlink(&real, &alias).unwrap();
        let plain = real.join("../real/config");
        assert_eq!(
            fsio::resolve_linked_directory(plain.clone())
                .unwrap()
                .as_os_str(),
            plain.as_os_str()
        );
        let config = fsio::resolve_linked_directory(alias.join("config")).unwrap();
        assert_eq!(config, real.join("config"));
        let profile = config.join(crate::version::product_name());
        let (tx, _rx) = futures::channel::mpsc::unbounded();
        drop(
            instance::Instance::claim(&profile, &[], false, tx)
                .unwrap()
                .unwrap(),
        );
        fs::remove_dir_all(&profile).unwrap();
        symlink(&real, &profile).unwrap();
        let (tx, _rx) = futures::channel::mpsc::unbounded();
        assert!(instance::Instance::claim(&profile, &[], false, tx).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn q85_open_refuses_non_utf8_pdf_and_image() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

        let dir = tempfile::tempdir().unwrap();
        for name in [b"bad\xff.pdf", b"bad\xff.png"] {
            let path = dir.path().join(OsStr::from_bytes(name));
            assert_eq!(probe(path).err().unwrap().code, "invalid-source");
        }
    }

    #[cfg(unix)]
    #[test]
    fn q85_forwarded_non_utf8_file_is_refused_by_the_owner() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().canonicalize().unwrap().join("profile");
        let bad = dir.path().join(OsStr::from_bytes(b"bad\xff.pdf"));
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let owner = instance::Instance::claim(&profile, &[], false, tx).unwrap();
        let (tx, _) = futures::channel::mpsc::unbounded();
        assert!(
            instance::Instance::claim(&profile, std::slice::from_ref(&bad), false, tx)
                .unwrap()
                .is_none()
        );
        let Activation::Open(mut paths) = rx.try_recv().unwrap() else {
            panic!("missing forwarded files");
        };
        let received = paths.remove(0);
        assert_eq!(received, bad);
        assert_eq!(probe(received).err().unwrap().code, "invalid-source");
        drop(owner);
    }

    /// The working copy of a locked or damaged PDF would open whatever has the name by now.
    #[test]
    fn a_file_that_replaced_the_written_one_never_opens_through_a_working_copy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pages.pdf");
        std::fs::write(&path, b"%PDF-1.4\n").unwrap();
        let picked = Grant::acquire(path.clone()).unwrap();
        let content = witness::content_of_path(&path, 9).unwrap();
        let written = picked.clone().just_written(&content);
        let elsewhere = picked.clone().just_written("content-v2:9:");
        for code in ["encrypted", "corrupt-xref"] {
            assert!(crate::pilot_edit::opens_prepared(code));
            let code_of = |grant| refused(grant, Error::new(code, "")).code;
            assert_eq!(code_of(&picked), code);
            assert_eq!(code_of(&written), "unverified");
            assert_eq!(code_of(&elsewhere), "replaced");
        }
        let other = || Error::new("io", "no process");
        assert_eq!(refused(&written, other()).code, "io");
        std::fs::write(&path, b"another file").unwrap();
        assert_eq!(refused(&written, other()).code, "replaced");
        std::fs::remove_file(&path).unwrap();
        assert_eq!(refused(&written, other()).code, "unverified");
    }

    /// Only bytes that were read prove another file.
    #[test]
    fn a_written_file_that_cannot_be_read_is_not_called_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pages.pdf");
        std::fs::write(&path, b"%PDF-1.4\n").unwrap();
        let content = witness::content_of_path(&path, 9).unwrap();
        let code = |written: &str| probe_written(path.clone(), written).err().map(|it| it.code);
        assert_eq!(code(&content), None);
        assert_eq!(code("content-v2:9:").as_deref(), Some("replaced"));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(code(&content).as_deref(), Some("unverified"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::write(&path, b"%PDF-1.4\n").unwrap();
            std::fs::set_permissions(&path, PermissionsExt::from_mode(0o0)).unwrap();
            // The superuser reads it all the same.
            if std::fs::File::open(&path).is_err() {
                assert_eq!(code(&content).as_deref(), Some("unverified"));
            }
        }
        assert_eq!(
            open_error_key("unverified", Some(&path)),
            "errors.file.extractedUnchecked"
        );
    }

    #[test]
    fn a_missing_image_is_refused_before_conversion() {
        let dir = tempfile::tempdir().unwrap();
        let error = probe(dir.path().join("missing.png")).err().unwrap();
        assert_eq!(error.code, "not-found");
    }

    #[test]
    fn an_empty_pdf_is_refused_before_starting_a_reader_or_repair() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("empty.pdf");
        std::fs::write(&path, []).unwrap();
        let error = Opened::open(path, None, Default::default(), None)
            .err()
            .unwrap();
        assert_eq!(error.code, "empty-pdf");
        assert!(!crate::pilot_edit::opens_prepared(&error.code));
    }

    #[test]
    fn one_selection_of_pictures_waits_for_its_headers_but_a_pdf_opens_separately() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("picture");
        let jpg = dir.path().join("two.jpg");
        let pdf = dir.path().join("report.2024");
        std::fs::write(&png, b"\x89PNG\r\n\x1a\n").unwrap();
        std::fs::write(&jpg, b"\xff\xd8\xff").unwrap();
        std::fs::write(&pdf, b"%PDF-1.7").unwrap();
        for (paths, mixed) in [
            ([&png, &jpg], false),
            ([&jpg, &png], false),
            ([&jpg, &pdf], true),
        ] {
            let mut queue = Queue::<_, ()>::default();
            let files = paths.map(PathBuf::clone).to_vec();
            queue.enqueue(files.clone()).unwrap();
            let mut probes = queue.start_probes();
            let (id, path) = probes.pop().unwrap();
            queue.identified(id, probe(path));
            assert!(queue.ready_pictures().is_none());
            if !mixed {
                assert!(queue.start().is_empty());
            }
            let (id, path) = probes.pop().unwrap();
            queue.identified(id, probe(path));
            if mixed {
                assert!(queue.ready_pictures().is_none());
                assert_eq!(queue.start().len(), 2);
            } else {
                let group = queue.ready_pictures().unwrap();
                assert_eq!(queue.take_pictures(&group), files);
                assert!(queue.items.is_empty());
            }
        }
    }

    #[gpui::test]
    fn pictures_chosen_together_go_in_natural_name_order(cx: &mut gpui::TestAppContext) {
        use crate::workspace::window::{self, Seed};
        let dir = tempfile::tempdir().unwrap();
        let chosen = ["page 10.png", "page 2.png", "page 1.png"];
        let files: Vec<_> = chosen.iter().map(|name| dir.path().join(name)).collect();
        for path in &files {
            std::fs::write(path, b"\x89PNG\r\n\x1a\n").unwrap();
        }
        let options = cx.update(session::tests::test_session);
        cx.update(|cx| window::open(options, vec![Seed::blank()], None, cx));
        cx.run_until_parked();
        cx.update(|cx| {
            submit(files.clone(), cx);
            let workspace = cx.global_mut::<Workspace>();
            workspace.presenting = false;
            let queue = &mut workspace.queue;
            queue.probing = 0;
            for (id, path) in queue.start_probes() {
                queue.identified(id, probe(path));
            }
            pump(cx);
        });
        cx.run_until_parked();
        let names = cx.read(|cx| {
            let window = session::workspaces(cx)[0].read(cx).unwrap();
            window
                .active_viewer()
                .unwrap()
                .read(cx)
                .combine_names_for_test()
        });
        assert_eq!(names, ["page 1.png", "page 2.png", "page 10.png"]);
    }

    #[gpui::test]
    fn stalled_picture_and_late_reply_keep_natural_name_order(cx: &mut gpui::TestAppContext) {
        check_stalled_picture(
            cx,
            &["page 10.png", "page 2.png", "page 1.png"],
            &["page 1.png", "page 10.png"],
            &["page 1.png", "page 2.png", "page 10.png"],
            false,
        );
    }

    #[gpui::test]
    fn stalled_picture_cancel_ignores_a_late_answer(cx: &mut gpui::TestAppContext) {
        check_stalled_picture(cx, &["z.png", "slow.png"], &["z.png"], &["z.png"], true);
    }

    fn check_stalled_picture(
        cx: &mut gpui::TestAppContext,
        chosen: &[&str],
        ready: &[&str],
        final_names: &[&str],
        cancel_slow: bool,
    ) {
        use crate::workspace::window::{self, Seed};
        let dir = tempfile::tempdir().unwrap();
        let files: Vec<_> = chosen.iter().map(|name| dir.path().join(name)).collect();
        for path in &files {
            std::fs::write(path, b"\x89PNG\r\n\x1a\n").unwrap();
        }
        let options = cx.update(session::tests::test_session);
        cx.update(|cx| window::open(options, vec![Seed::blank()], None, cx));
        cx.run_until_parked();
        let names = |cx: &gpui::TestAppContext| {
            cx.read(|cx| {
                let window = session::workspaces(cx)[0].read(cx).unwrap();
                window
                    .active_viewer()
                    .unwrap()
                    .read(cx)
                    .combine_names_for_test()
            })
        };
        let slow = cx.update(|cx| {
            submit(files.clone(), cx);
            // The test workspace reserves the probe slots. Return real probes in reverse
            // order, withholding just the second until after the batch deadline.
            let workspace = cx.global_mut::<Workspace>();
            workspace.presenting = false;
            let queue = &mut workspace.queue;
            queue.probing = 0;
            let mut probes = queue.start_probes();
            let slow = probes.remove(1);
            for (id, path) in probes.into_iter().rev() {
                queue.identified(id, probe(path));
            }
            pump(cx);
            slow
        });
        cx.run_until_parked();
        cx.executor().advance_clock(FIRST_BATCH_BUDGET);
        cx.run_until_parked();
        assert_eq!(names(cx), ready);
        cx.read(|cx| assert_eq!(pending_file(cx), files[1].file_name()));
        cx.update(|cx| {
            if cancel_slow {
                cancel(cx);
            }
            cx.global_mut::<Workspace>()
                .queue
                .identified(slow.0, probe(slow.1));
            pump(cx);
        });
        cx.run_until_parked();
        assert_eq!(names(cx), final_names);
        cx.read(|cx| assert_eq!(pending(cx), 0));
    }

    #[test]
    fn a_readable_fifth_path_can_start_while_four_grants_are_stalled() {
        let mut queue = Queue::default();
        let last = queue
            .enqueue((1..=5).map(|i| format!("{i}.pdf").into()).collect())
            .unwrap();
        assert_eq!(queue.start_probes().len(), 5);
        queue.probed(last, "pin");
        assert_eq!(queue.start(), [(last, "pin")]);
        queue.complete(last, "fifth");
        assert!(queue.ready().is_none());
        queue.expire(last);
        assert_eq!(
            queue.ready(),
            Some(("5.pdf".into(), "fifth", false, None, false))
        );
        assert!(queue.ready().is_none());
    }

    #[test]
    fn only_accepted_external_requests_promote_a_matching_open() {
        let mut queue = Queue::<(), ()>::default();
        let path = PathBuf::from("shared.pdf");
        queue.enqueue(vec![path.clone()]).unwrap();
        queue
            .enqueue_with(
                vec![path.clone()],
                None,
                false,
                Some("written".into()),
                Origin::Ordinary,
            )
            .unwrap();
        let mut too_many = vec![path.clone()];
        too_many.extend((0..MAX_FILES).map(|i| PathBuf::from(format!("{i}.pdf"))));
        assert_eq!(
            queue.enqueue_with(too_many, None, false, None, Origin::External),
            Err(MAX_FILES + 2)
        );
        assert!(queue.items.iter().all(|item| !item.external));
        assert_eq!(
            queue.enqueue_with(vec![path], None, false, None, Origin::External),
            Ok(2)
        );
        for (id, _) in queue.start_probes() {
            queue.probed(id, ());
        }
        for (id, ()) in queue.start() {
            queue.complete(id, ());
        }
        assert!(queue.ready().unwrap().4);
        assert!(!queue.ready().unwrap().4);
    }

    #[test]
    fn only_distinct_paths_count_toward_the_open_limit() {
        let mut queue = Queue::<(), ()>::default();
        let paths = vec![PathBuf::from("first.pdf"); MAX_FILES + 1];
        assert_eq!(queue.enqueue(paths), Ok(1));
        assert_eq!(
            queue.enqueue((1..MAX_FILES).map(|i| format!("{i}.pdf").into()).collect()),
            Ok(MAX_FILES as u64)
        );
        assert_eq!(
            queue.enqueue(vec!["first.pdf".into()]),
            Ok(MAX_FILES as u64)
        );
        assert_eq!(
            queue.enqueue(vec!["first.pdf".into(), "extra.pdf".into()]),
            Err(MAX_FILES + 1)
        );
        assert_eq!(queue.items.len(), MAX_FILES);
        assert_eq!(queue.items[0].path, Path::new("first.pdf"));
    }

    #[test]
    fn stalled_probe_skips_once_then_delivers_once_without_stealing_other_grants() {
        let mut queue = Queue::default();
        let last = queue
            .enqueue(vec![
                "folder/stall.pdf".into(),
                "ok.djvu".into(),
                "bad".into(),
                "ok.djvu".into(),
            ])
            .unwrap();
        assert_eq!(queue.start_probes().len(), 3);
        queue.probed(3, ());
        queue.probed(2, ());
        assert_eq!(queue.start(), [(2, ()), (3, ())]);
        assert!(queue.single_file().is_none());
        queue.complete(3, "bad");
        queue.complete(2, "ok");
        assert!(queue.ready().is_none());
        queue.expire(last);
        assert_eq!(queue.ready().unwrap().1, "ok");
        assert_eq!(queue.ready().unwrap().1, "bad");
        assert_eq!(queue.single_file().unwrap(), "stall.pdf");
        assert!(queue.start().is_empty());
        queue.probed(1, ());
        assert_eq!(queue.start(), [(1, ())]);
        queue.complete(1, "first");
        assert_eq!(queue.ready().unwrap().1, "first");
        assert!(queue.ready().is_none());
        queue.enqueue(vec!["cancel.pdf".into()]).unwrap();
        let id = queue.start_probes()[0].0;
        queue.probed(id, ());
        let id = queue.start()[0].0;
        queue.items.clear();
        queue.complete(id, "late");
        assert!(queue.single_file().is_none());
        assert!(queue.ready().is_none());
        assert_eq!(queue.active, 0);
    }

    #[test]
    fn cancellation_cannot_oversubscribe_open_jobs_or_revive_an_abandoned_batch() {
        let mut queue = Queue::default();
        let files = (0..MAX_FILES)
            .map(|i| PathBuf::from(format!("{i}.pdf")))
            .collect();
        queue.enqueue(files).unwrap();
        assert_eq!(queue.enqueue(vec!["excess.pdf".into()]), Err(MAX_FILES + 1));
        for (id, _) in queue.start_probes() {
            queue.probed(id, ());
        }
        let original = queue.start();
        assert_eq!(original.len(), PARALLEL);
        // Completed opens held behind the first one still own a session.
        queue.complete(original[1].0, 42);
        assert!(queue.start().is_empty());
        queue.items.clear();
        queue
            .enqueue(vec!["new.pdf".into(), "another.pdf".into()])
            .unwrap();
        for (id, _) in queue.start_probes() {
            queue.probed(id, ());
        }
        let next = queue.start();
        assert_eq!(next.len(), 1);
        queue.complete(original[0].0, 1);
        assert!(queue.ready().is_none());
        assert_eq!(queue.start().len(), 1);
        queue.complete(next[0].0, 2);
        assert_eq!(
            queue.ready().unwrap(),
            (PathBuf::from("new.pdf"), 2, false, None, false)
        );
    }

    #[test]
    fn cancelled_grants_stay_bounded_until_the_file_open_returns() {
        let mut queue = Queue::<_, ()>::default();
        queue
            .enqueue((0..MAX_FILES).map(|i| format!("{i}.pdf").into()).collect())
            .unwrap();
        let old = queue.start_probes();
        assert_eq!(old.len(), MAX_PROBES);
        queue.items.clear();
        let latest = queue.enqueue(vec!["new.pdf".into()]).unwrap();
        assert!(queue.start_probes().is_empty());
        queue.probed(old[0].0, "abandoned");
        assert!(queue.start().is_empty());
        assert_eq!(queue.start_probes(), [(latest, PathBuf::from("new.pdf"))]);
        queue.probed(latest, "new");
        assert_eq!(queue.start(), [(latest, "new")]);
    }

    /// Sixteen files on a drive that never answers, or the same cancelled: another file still opens.
    #[test]
    fn a_probe_that_takes_long_leaves_its_place() {
        for cancelled in [false, true] {
            let mut queue = Queue::<_, ()>::default();
            let far = (0..MAX_PROBES).map(|i| format!("far-{i}.pdf").into());
            queue.enqueue(far.collect()).unwrap();
            let hung = queue.start_probes();
            if cancelled {
                queue.items.clear();
            }
            let near = queue.enqueue(vec!["near.pdf".into()]).unwrap();
            assert!(queue.start_probes().is_empty());
            for (id, _) in &hung {
                queue.probe_takes_long(*id);
            }
            assert_eq!(
                queue.start_probes(),
                [(near, PathBuf::from("near.pdf"))],
                "{cancelled}"
            );
            queue.probed(near, "near");
            // A late answer gives no place back twice.
            queue.probed(hung[0].0, "far");
            assert_eq!(
                (queue.probing, queue.long_probes.len()),
                (0, MAX_PROBES - 1)
            );
        }
    }

    /// Every reader waits for a drive that never answers, also after Cancel: a file on this computer still opens.
    #[test]
    fn silent_readers_never_have_the_place_of_a_local_file() {
        for cancelled in [false, true] {
            let mut queue = Queue::<_, &str>::default();
            let add = |queue: &mut Queue<_, _>, name: &str, is_local| {
                let id = queue.enqueue(vec![name.into()]).unwrap();
                queue.start_probes();
                if is_local {
                    queue.found_local(id);
                }
                queue.probed(id, "grant");
                id
            };
            for i in 0..MAX_LONG + PARALLEL {
                let far = add(&mut queue, &format!("far-{i}.pdf"), false);
                assert_eq!(queue.start().len(), 1);
                queue.takes_long(far);
            }
            if cancelled {
                queue.items.clear();
            }
            let more = add(&mut queue, "far.pdf", false);
            let first = add(&mut queue, "first.pdf", true);
            let second = add(&mut queue, "second.pdf", true);
            assert_eq!(queue.start(), [(first, "grant")], "{cancelled}");
            assert!(queue.start().is_empty(), "one at a time");
            queue.complete(first, "opened");
            assert_eq!(queue.start(), [(second, "grant")], "{cancelled}");
            // A disk of this computer can fail as well, and has no more readers than anyone.
            queue.takes_long(second);
            for i in 0..PARALLEL {
                let near = add(&mut queue, &format!("near-{i}.pdf"), true);
                let started = queue.start();
                assert_eq!(started.len(), usize::from(i + 1 < PARALLEL), "{i}");
                queue.long.extend((!started.is_empty()).then_some(near));
            }
            assert!(
                queue
                    .items
                    .iter()
                    .any(|item| item.id == more && item.grant.is_some())
            );
        }
    }

    #[test]
    fn queue_accepts_256_files_while_bounding_concurrent_probes() {
        let mut queue = Queue::<(), ()>::default();
        let files: Vec<PathBuf> = (0..100).map(|i| format!("doc-{i}.pdf").into()).collect();
        assert!(queue.enqueue(files).is_ok());
        assert_eq!(queue.start_probes().len(), MAX_PROBES);
    }

    #[test]
    fn input_suffix_detection_preserves_the_literal_name() {
        let cwd = std::env::current_dir().unwrap();
        for name in ["\"quoted.pdf\"", "'book.DjVu'\u{a0}", "scan.PNG \u{feff}\""] {
            let path = argument(name.into(), &cwd);
            assert_eq!(path, cwd.join(name));
            assert!(ending(&path).is_some());
        }
        assert!(ending(Path::new("\"book.pdf.exe\"")).is_none());
    }

    #[test]
    fn a_name_that_says_nothing_opens_as_what_the_file_is() {
        let dir = tempfile::tempdir().unwrap();
        let written = |name: &str, bytes: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let djvu = b"AT&TFORM\0\0\0\x20DJVUINFO";
        for (name, bytes, expected) in [
            ("attachment", &b"%PDF-1.7\n"[..], "pdf"),
            ("Invoice 12.2024", b"\r\n%PDF-1.4\n", "pdf"),
            ("scan", b"II*\0\x08\0\0\0", "tif"),
            ("scan.part", b"MM\0*\0\0\0\x08", "tif"),
            ("picture", b"\x89PNG\r\n\x1a\n\0\0", "png"),
            ("photo", b"\xff\xd8\xff\xe0\0\x10JFIF", "jpg"),
            ("book", djvu, "djvu"),
        ] {
            let path = written(name, bytes);
            assert_eq!(format(&path), Some(expected), "{name}");
            match expected {
                "pdf" | "djvu" => {
                    let grant = probe(path.clone()).unwrap();
                    assert_eq!(grant.path, path);
                    assert_eq!(grant.is_djvu(), expected == "djvu");
                }
                _ => assert_eq!(probe(path).err().unwrap().code, "image", "{name}"),
            }
        }
        // A known ending is believed: the engine names what is wrong with the file.
        assert_eq!(format(&written("a.djvu", b"%PDF-1.7")), Some("djvu"));
        for (name, bytes) in [
            ("letter.docx", &b"PK\x03\x04"[..]),
            ("notes", b"text"),
            ("nothing", b""),
        ] {
            let error = probe(written(name, bytes)).err().unwrap();
            assert_eq!(
                open_error_key(&error.code, None),
                "errors.file.unsupportedFileType",
                "{name}"
            );
        }
        assert_eq!(
            probe(dir.path().join("gone")).err().unwrap().code,
            "not-found"
        );
    }

    #[test]
    fn invocation_spelling_is_preserved_and_remote_urls_are_not_local_grants() {
        let cwd = std::env::current_dir().unwrap();
        let path = cwd.join("a #1 ܫ.pdf ");
        assert_eq!(argument("a #1 ܫ.pdf ".into(), &cwd), path);
        assert_eq!(
            argument(
                url::Url::from_file_path(&path).unwrap().as_str().into(),
                &cwd
            ),
            path
        );
        assert!(file_url("https://example.com/a.pdf").is_none());
        assert_eq!(
            file_url("file://server/share/a.pdf").is_some(),
            cfg!(windows)
        );
        assert!(file_url("file:///a.pdf?q=1").is_none());
    }

    #[cfg(windows)]
    #[test]
    fn a_network_share_path_survives_forwarding_to_the_running_app() {
        let path = PathBuf::from(r"\\server\share\a #1 ܫ.pdf");
        let url = url::Url::from_file_path(&path).unwrap();
        assert_eq!(file_url(url.as_str()), Some(path));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_startup_disables_glyph_dilation_and_keeps_other_argument_defaults() {
        use objc2_core_foundation::{
            CFNumber, CFPreferencesCopyAppValue, CFString, kCFPreferencesCurrentApplication,
        };
        use objc2_foundation::{
            NSArgumentDomain, NSMutableCopying, NSNumber, NSUserDefaults, ns_string,
        };

        let defaults = NSUserDefaults::standardUserDefaults();
        // SAFETY: Foundation exports these domain identifiers as immutable constants.
        let (domain, app) = unsafe { (NSArgumentDomain, kCFPreferencesCurrentApplication) };
        let original = defaults.volatileDomainForName(domain);
        let arguments = original.mutableCopy();
        arguments.insert(ns_string!("AppleFontSmoothing"), &NSNumber::new_i32(2));
        arguments.insert(ns_string!("EVBTestOtherDefault"), &NSNumber::new_i32(37));
        // SAFETY: Both additions are string keys with property-list values.
        unsafe { defaults.setVolatileDomain_forName(&arguments, domain) };

        match_stable_font_smoothing();
        let number = |key| {
            CFPreferencesCopyAppValue(&CFString::from_str(key), app)?
                .downcast_ref::<CFNumber>()?
                .as_i64()
        };
        let result = (number("AppleFontSmoothing"), number("EVBTestOtherDefault"));
        // SAFETY: Restore the unmodified dictionary obtained from this domain.
        unsafe { defaults.setVolatileDomain_forName(&original, domain) };
        assert_eq!(result, (Some(0), Some(37)));
    }

    #[test]
    fn closing_last_window_keeps_macos_app_running_unless_diagnostic_or_quitting() {
        assert_eq!(
            should_quit_when_last_window_closes(false, false),
            !cfg!(target_os = "macos")
        );
        assert!(should_quit_when_last_window_closes(true, false));
        assert!(should_quit_when_last_window_closes(false, true));
    }

    #[test]
    fn open_and_recovery_notices_use_the_registered_language_and_counts() {
        use crate::shell::catalog::{LANGUAGES, Strings};
        for (index, (locale, _)) in LANGUAGES.iter().enumerate() {
            let strings = Strings::new(index);
            assert!(
                strings
                    .text("errors.file.openPermissionDenied")
                    .contains("{name}"),
                "{locale}"
            );
            for count in [0, 1, 2, 15] {
                let restored = strings.count("errors.workspace.panicRecovery", count);
                assert!(
                    restored.contains(&count.to_string()),
                    "{locale}: {restored}"
                );
                let limit = strings.count("errors.file.openLimit", count);
                assert!(
                    limit.contains(&count.to_string()) && limit.contains("{limit}"),
                    "{locale}: {limit}"
                );
            }
        }
    }

    #[test]
    fn open_error_classifies_online_only_and_disk_full_without_blaming_local_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cloud.pdf");
        std::fs::write(&path, b"%PDF-1.4\n").unwrap();

        let local = classify_open_error(&path, Error::new("permission-denied", "denied"));
        assert_eq!(local.code, "permission-denied");
        assert_eq!(
            open_error_key(&local.code, Some(&path)),
            "errors.file.openPermissionDenied"
        );

        let _fake = online::FakeOnline::mark(&path);
        #[cfg(target_os = "macos")]
        let recall = std::io::Error::from_raw_os_error(60);
        #[cfg(all(unix, not(target_os = "macos")))]
        let recall = std::io::Error::from_raw_os_error(110);
        #[cfg(windows)]
        let recall = std::io::Error::from_raw_os_error(
            windows_sys::Win32::Foundation::ERROR_CLOUD_FILE_PROVIDER_NOT_RUNNING as i32,
        );
        let online_err =
            classify_open_error(&path, Error::new("io", format!("read failed: {recall}")));
        assert_eq!(online_err.code, "online-only");
        assert_eq!(
            open_error_key(&online_err.code, Some(&path)),
            "errors.file.onlineOnly"
        );
        // Format/password errors on an online-only file stay format/password errors.
        let password = classify_open_error(&path, Error::new("needs-password", "encrypted"));
        assert_eq!(password.code, "needs-password");
    }

    #[test]
    fn open_error_does_not_misclassify_disk_full_or_native_failure_as_online_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cloud.pdf");
        std::fs::write(&path, b"%PDF-1.4\n").unwrap();
        let _fake = online::FakeOnline::mark(&path);

        #[cfg(unix)]
        let enospc = std::io::Error::from_raw_os_error(28);
        #[cfg(windows)]
        let enospc = std::io::Error::from_raw_os_error(112);
        let full = classify_open_error(
            &path,
            Error::new("io", format!("hydration failed: {enospc}")),
        );
        assert_eq!(full.code, "disk-full");

        let scratch_err = classify_open_error(
            &path,
            Error::new("native-failure", "failed to create scratch directory"),
        );
        assert_eq!(scratch_err.code, "native-failure");
    }
}
