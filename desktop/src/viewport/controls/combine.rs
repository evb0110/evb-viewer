//! Combine Files to PDF page, matching Stable's `CombinePdfPage.vue`,
//! `CombinePdfFileList.vue`, `CombinePdfOptions.vue`, `useCombinePdfQueue.ts`,
//! and `useCombinePdfOperation.ts`: hosted inside the Start tab's unified shell
//! (no modal dialog). Empty state shows only the drop zone with icon, title,
//! description and primary Choose Files button; adding files switches to the
//! compact Add More drop zone plus Output Order workbench with drag & keyboard
//! reordering, row removal, Clear, `ui::Switch` for matching image widths,
//! progress with Cancel, and pending-result Save As / Discard / Retry handling.
//! Drag-and-drop from the OS file manager adds files directly to the queue.
use super::{Viewer, settings_page::StartRailSection, status_bar::format_bytes};
use crate::shell::status::{Message as _, Voice};
use crate::ui::ControlStates as _;
use crate::{
    application::update,
    engine::Error,
    jobs::{self, Stop},
    pilot_edit::{
        PilotEdit, combine,
        combine_progress::{self, Progress},
    },
    shell::{
        catalog::Strings,
        icons,
        settings::Settings,
        theme::{KeyboardControl, Theme},
    },
    ui::{self, Heading as _, SwitchSize, ToastItem, ToastTone, TooltipExt as _, tokens},
    worker,
    workspace::{
        close::{Job, JobKind},
        document, session,
    },
};
use gpui::{
    AnyElement, App, ClickEvent, Context, FontWeight, Hsla, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Role, ScrollHandle, SharedString, Window, div,
    prelude::*, px, relative, svg,
};
use gpui_component::scroll::ScrollableElement as _;
use serde_json::json;
use std::{
    cmp::Ordering,
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    sync::atomic::{AtomicU64, Ordering as AtomicOrdering},
};

pub(super) const COMBINE_NARROW_WIDTH: f32 = 520.0;

static NEXT_COMBINE_GENERATION: AtomicU64 = AtomicU64::new(1);

fn next_combine_generation() -> u64 {
    NEXT_COMBINE_GENERATION.fetch_add(1, AtomicOrdering::Relaxed)
}

/// Page-count & health probe state for one queued Combine input file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::viewport) enum ProbeState {
    Reading,
    Unknown,
    Ready(u32),
    Failed(&'static str),
}

/// One queued input file in the Combine workbench.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::viewport) struct CombineFile {
    pub id: u64,
    pub path: PathBuf,
    pub name: String,
    pub size: Option<u64>,
    pub is_image: bool,
    pub probe: ProbeState,
    /// Sent by the file manager, in no useful order.
    sent: bool,
}

/// A generated PDF ready to open.
pub(in crate::viewport) struct CombinedResult {
    edits: PilotEdit,
    name: PathBuf,
    pages: u64,
    losses: Vec<combine::FileLoss>,
}

/// A finished combined PDF kept in its existing `Combined` scratch holder because the app store
/// refused it for a storage reason.
#[derive(Clone)]
pub(in crate::viewport) struct KeptCombined {
    combined: Arc<combine::Combined>,
    /// Stable across a refused first commit and every retry of these bytes.
    adoption: String,
    name: PathBuf,
    /// The app data folder whose disk needs free space.
    folder: PathBuf,
    /// Size of the finished PDF in bytes, when known.
    size_bytes: Option<u64>,
    /// Original input files, guarded against overwrite when saving elsewhere.
    inputs: Vec<PathBuf>,
    /// Unique job identity for close confirmation (`workspace::close::Job`).
    run: u64,
}

impl KeptCombined {
    /// The worker owns the scratch through the comparison. Neither a closing
    /// window nor the application has to wait for the disk to answer.
    fn retire(self, cx: &mut App) {
        let store = cx
            .try_global::<session::Session>()
            .and_then(|s| s.store.clone());
        let receipt = cx.background_executor().spawn(async move {
            let Some(store) = store else { return Ok(None) };
            let file = self.name.file_name().unwrap_or_default().to_string_lossy();
            #[cfg(test)]
            crate::store::drill::testing::wait_for_comparison().await;
            crate::store::directory::DocumentDirectory::existing_generated(
                &store,
                &file,
                &self.adoption,
                &self.combined.output.path,
            )
            .and_then(|doc| doc.map(|d| d.remove()).transpose())
        });
        cx.spawn(async move |cx| {
            if let Err(error) = receipt.await {
                crate::app_log::error(&format!("cannot settle combined document: {error}"));
                cx.update(|cx| {
                    session::add_lasting_notice(text(cx, "combinePdf.unverifiedCopy"), cx)
                });
            }
        })
        .detach();
    }
}

enum CombinedOutcome {
    Opened(Box<CombinedResult>),
    Kept(KeptCombined),
    /// Pre-combine off-thread admission refused every remaining row (empty or missing).
    NothingAdmitted,
}

struct SettledAdmission {
    sizes: Vec<(u64, u64)>,
    refused_ids: Vec<u64>,
    admitted_count: usize,
}

enum KeptAction {
    Picking,
    Retrying(Stop),
    SavingCopy(Stop),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CombineNotice {
    seq: u64,
    message: String,
    detail: Option<String>,
    error_id: Option<String>,
}

pub(in crate::viewport) struct CombinePage {
    files: Vec<CombineFile>,
    next_id: u64,
    /// Process-unique page/queue generation so closed or cleared pages never affect new rows.
    generation: u64,
    /// Unknown endings need a header read. Keep batches in drop order; dropping
    /// the page or clearing the list cancels delivery of the whole chain.
    probing: Option<(usize, gpui::Task<()>)>,
    match_widths: bool,
    /// The active run, where it is, and its supervisor owner id (for Task Manager).
    running: Option<(Stop, Progress, jobs::OwnerId)>,
    /// Reply channel receiving probe deliveries from the shared process-wide Combine reader.
    probe_reply: Option<futures::channel::mpsc::UnboundedSender<combine::ProbeDelivery>>,
    /// Active cancellation token per row ID for discarding stale or retried probe deliveries.
    probe_stops: HashMap<u64, Stop>,
    /// Finished result kept in job scratch when storing into the app data folder ran out of space.
    kept: Option<KeptCombined>,
    /// Active retry or Save As action on `kept`.
    kept_action: Option<KeptAction>,
    /// Rejected extensions and unreadable rows in the current addition.
    skipped: usize,
    /// Selected row index for keyboard reordering (`Alt+Up`/`Alt+Down`) and removal (`Delete`).
    selected: Option<usize>,
    /// The user moved a row, so the order is theirs now.
    reordered: bool,
    /// Pointer drag-to-reorder source index.
    drag_from: Option<usize>,
    /// Polite status announcement for assistive tech after reordering.
    announcement: Option<String>,
    /// One-time warning or failure routed into the window toast stack.
    notice: Option<CombineNotice>,
    next_notice_seq: u64,
    scroll: ScrollHandle,
    /// The height of the list's first two rows as last laid out: it never gets lower.
    list_floor: Option<gpui::Pixels>,
}

impl Drop for CombinePage {
    fn drop(&mut self) {
        self.stop();
        combine::probe_lane().cancel(self.generation, None);
    }
}

type Ran = combine_progress::Ran<Result<CombinedOutcome, Option<Error>>>;

fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

fn icon_svg(name: &str, size: f32, color: Hsla) -> Option<gpui::Svg> {
    icons::svg(name).map(|data| {
        svg()
            .data(data)
            .size(px(size))
            .text_color(color)
            .flex_none()
    })
}

/// Text order in which 2 comes before 10.
fn natural(a: &str, b: &str) -> Ordering {
    let (a, b) = (a.to_lowercase(), b.to_lowercase());
    let (mut a, mut b) = (a.as_str(), b.as_str());
    let digits = |text: &str| {
        text.find(|c: char| !c.is_ascii_digit())
            .unwrap_or(text.len())
    };
    loop {
        let (m, n) = (digits(a), digits(b));
        let order = if m > 0 && n > 0 {
            let (x, y) = (
                a[..m].trim_start_matches('0'),
                b[..n].trim_start_matches('0'),
            );
            (a, b) = (&a[m..], &b[n..]);
            x.len().cmp(&y.len()).then_with(|| x.cmp(y))
        } else {
            let (mut x, mut y) = (a.chars(), b.chars());
            let (first, second) = (x.next(), y.next());
            if first.is_none() && second.is_none() {
                return Ordering::Equal;
            }
            (a, b) = (x.as_str(), y.as_str());
            first.cmp(&second)
        };
        if order.is_ne() {
            return order;
        }
    }
}

/// `scan.png` comes before `scan 2.png`, so the ending counts last.
fn by_name(a: &Path, b: &Path) -> Ordering {
    let stem = |path: &Path| {
        path.file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    };
    natural(&stem(a), &stem(b)).then_with(|| a.cmp(b))
}

fn probe_error_key(path: &Path, code: &str) -> &'static str {
    match code {
        "encrypted" | "needs-password" => "combinePdf.passwordProtected",
        "invalid" => "errors.file.invalid",
        _ => crate::application::open_error_key(code, Some(path)),
    }
}

fn prepare(paths: Vec<PathBuf>) -> Vec<Option<CombineFile>> {
    paths
        .into_iter()
        .map(|path| {
            let meta = std::fs::metadata(&path).ok()?;
            let size = meta.len();
            if !meta.is_file() || size == 0 {
                return None;
            }
            let format = crate::application::format(&path)?;
            Some(CombineFile {
                id: 0,
                is_image: combine::image_format(format),
                name: path.file_name()?.to_string_lossy().into_owned(),
                path,
                size: Some(size),
                probe: ProbeState::Reading,
                sent: false,
            })
        })
        .collect()
}

impl CombinePage {
    #[cfg(test)]
    pub(super) fn list_overflow(&self) -> gpui::Pixels {
        self.scroll.max_offset().y
    }

    pub(in crate::viewport) fn new() -> Self {
        Self {
            files: Vec::new(),
            next_id: 1,
            generation: next_combine_generation(),
            probing: None,
            match_widths: true,
            running: None,
            probe_reply: None,
            probe_stops: HashMap::new(),
            skipped: 0,
            kept: None,
            kept_action: None,
            selected: None,
            reordered: false,
            drag_from: None,
            announcement: None,
            notice: None,
            next_notice_seq: 0,
            scroll: ScrollHandle::new(),
            list_floor: None,
        }
    }

    /// The page as it opens in another window. Only an idle page moves.
    pub(super) fn moved(&self) -> Self {
        let mut page = Self::new();
        page.files = self.files.clone();
        page.next_id = self.next_id;
        page.match_widths = self.match_widths;
        page.selected = self.selected;
        page.skipped = self.skipped;
        page.reordered = self.reordered;
        // The toast keeps its id, so the next one cannot take over its countdown.
        page.notice = self.notice.clone();
        page.next_notice_seq = self.next_notice_seq;
        page
    }

    pub(super) fn has_files(&self) -> bool {
        !self.files.is_empty()
    }

    pub(super) fn has_failed_files(&self) -> bool {
        self.files
            .iter()
            .any(|file| matches!(file.probe, ProbeState::Failed(_)))
    }

    pub(super) fn total_ready_pages(&self) -> Option<u64> {
        if self.files.is_empty() {
            return None;
        }
        let mut sum = 0u64;
        for file in &self.files {
            match file.probe {
                ProbeState::Ready(pages) => sum = sum.saturating_add(u64::from(pages)),
                ProbeState::Reading | ProbeState::Unknown | ProbeState::Failed(_) => return None,
            }
        }
        Some(sum)
    }

    pub(super) fn list_summary(&self, strings: &Strings) -> String {
        let files = strings.count("combinePdf.fileCount", self.files.len());
        match self.total_ready_pages() {
            Some(pages) => format!(
                "{files} · {}",
                strings.count("export.pageCount", pages as usize)
            ),
            None => files,
        }
    }

    pub(super) fn apply_probe_outcome(
        &mut self,
        generation: u64,
        id: u64,
        outcome: combine::ProbeOutcome,
    ) -> bool {
        if self.generation != generation {
            return false;
        }
        let Some(file) = self.files.iter_mut().find(|file| file.id == id) else {
            return false;
        };
        if outcome.size.is_some() {
            file.size = outcome.size;
        }
        file.probe = match outcome.status {
            combine::ProbeStatus::Admitted => ProbeState::Reading,
            combine::ProbeStatus::Pages(pages) => ProbeState::Ready(pages),
            combine::ProbeStatus::Unknown | combine::ProbeStatus::Unavailable => {
                ProbeState::Unknown
            }
            combine::ProbeStatus::Invalid(error) => {
                ProbeState::Failed(probe_error_key(&file.path, &error.code))
            }
        };
        true
    }

    fn remove_refused_row(&mut self, row_id: u64) -> bool {
        let Some(index) = self.files.iter().position(|file| file.id == row_id) else {
            return false;
        };
        self.files.remove(index);
        self.drag_from = None;
        self.selected = self
            .selected
            .map(|selected| selected - usize::from(selected > index))
            .filter(|_| !self.files.is_empty())
            .map(|selected| selected.min(self.files.len() - 1));
        true
    }

    pub(super) fn apply_probe_delivery(
        &mut self,
        delivery: combine::ProbeDelivery,
        strings: &Strings,
    ) -> bool {
        if delivery.stop.stopped() || self.generation != delivery.generation {
            return false;
        }
        if self
            .probe_stops
            .get(&delivery.row_id)
            .is_none_or(|stop| !stop.same(&delivery.stop))
        {
            return false;
        }
        if matches!(delivery.outcome.status, combine::ProbeStatus::Admitted) {
            if let Some(file) = self
                .files
                .iter_mut()
                .find(|file| file.id == delivery.row_id)
            {
                if delivery.outcome.size.is_some() {
                    file.size = delivery.outcome.size;
                }
                return true;
            }
            return false;
        }
        self.probe_stops.remove(&delivery.row_id);
        if !self.is_busy()
            && (delivery.outcome.size == Some(0)
                || matches!(delivery.outcome.status, combine::ProbeStatus::Unavailable))
        {
            if !self.remove_refused_row(delivery.row_id) {
                return false;
            }
            self.skipped += 1;
            self.set_notice(
                strings.count("combinePdf.unsupportedFiles", self.skipped),
                false,
            );
            return true;
        }
        self.apply_probe_outcome(delivery.generation, delivery.row_id, delivery.outcome)
    }

    pub(in crate::viewport) fn is_running(&self) -> bool {
        self.running.is_some()
    }

    pub(in crate::viewport) fn has_kept(&self) -> bool {
        self.kept.is_some()
    }

    pub(in crate::viewport) fn is_busy(&self) -> bool {
        self.is_running() || self.has_kept() || self.kept_action.is_some()
    }

    pub(in crate::viewport) fn stop(&self) {
        if let Some((stop, _, _)) = &self.running {
            stop.stop();
        }
        if let Some(KeptAction::SavingCopy(stop) | KeptAction::Retrying(stop)) = &self.kept_action {
            stop.stop();
        }
    }

    fn set_notice(&mut self, message: String, is_failure: bool) {
        self.set_notice_with_detail(message, None, is_failure);
    }

    fn set_notice_with_detail(
        &mut self,
        message: String,
        detail: Option<String>,
        is_failure: bool,
    ) {
        self.next_notice_seq = self.next_notice_seq.wrapping_add(1);
        self.notice = Some(CombineNotice {
            seq: self.next_notice_seq,
            message,
            detail: detail.filter(|d| !d.trim().is_empty()),
            error_id: is_failure.then(|| crate::store::fsio::random_hex(8)),
        });
    }

    /// Adds files with known endings to the queue without touching the filesystem on the UI thread.
    /// File size and page counts are read off-thread by the shared Combine background reader.
    pub(super) fn add_paths(&mut self, paths: Vec<PathBuf>, strings: &Strings) -> usize {
        if self.is_busy() {
            return 0;
        }
        let mut skipped = 0usize;
        for path in paths {
            if crate::application::ending(&path).is_none() {
                skipped += 1;
                continue;
            }
            self.append(path, None);
        }
        self.skipped = skipped;
        if skipped > 0 {
            self.set_notice(strings.count("combinePdf.unsupportedFiles", skipped), false);
        }
        skipped
    }

    /// Adds files whose format and size were already read off the UI thread.
    fn add_prepared(&mut self, paths: Vec<Option<CombineFile>>, strings: &Strings) -> usize {
        if self.is_busy() {
            return 0;
        }
        self.reordered &= !self.files.is_empty();
        let skipped = paths.iter().filter(|file| file.is_none()).count();
        for mut file in paths.into_iter().flatten() {
            file.id = self.next_id;
            self.next_id += 1;
            self.files.push(file);
            self.selected.get_or_insert(0);
        }
        self.skipped = skipped;
        if skipped > 0 {
            self.set_notice(strings.count("combinePdf.unsupportedFiles", skipped), false);
        }
        skipped
    }

    fn append(&mut self, path: PathBuf, size: Option<u64>) -> u64 {
        self.reordered &= !self.files.is_empty();
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let id = self.next_id;
        self.next_id += 1;
        self.files.push(CombineFile {
            id,
            is_image: crate::pilot_edit::combine::is_image(&path),
            path,
            name,
            size,
            probe: ProbeState::Reading,
            sent: false,
        });
        self.selected.get_or_insert(0);
        id
    }

    /// Adds files the file manager sent. It starts one process for each, and they arrive in any order,
    /// so these rows go by name among themselves. Rows the user added keep their places.
    fn add_sent(&mut self, paths: Vec<PathBuf>, strings: &Strings) -> usize {
        let before = self.files.len();
        let additions = self.add_paths(paths, strings);
        self.sort_sent(before);
        additions
    }

    fn add_sent_prepared(&mut self, paths: Vec<Option<CombineFile>>, strings: &Strings) -> usize {
        let before = self.files.len();
        let skipped = self.add_prepared(paths, strings);
        self.sort_sent(before);
        skipped
    }

    fn sort_sent(&mut self, before: usize) {
        for file in &mut self.files[before..] {
            file.sent = true;
        }
        if self.reordered {
            return;
        }
        // The user can be choosing or dragging a row while more arrive.
        let id = |row: Option<usize>, files: &[CombineFile]| Some(files.get(row?)?.id);
        let selected = id(self.selected, &self.files);
        let dragged = id(self.drag_from, &self.files);
        let (rows, mut sent): (Vec<_>, Vec<_>) = self
            .files
            .iter()
            .cloned()
            .enumerate()
            .filter(|(_, file)| file.sent)
            .unzip();
        sent.sort_by(|a, b| by_name(&a.path, &b.path));
        for (row, file) in rows.into_iter().zip(sent) {
            self.files[row] = file;
        }
        let row = |id: Option<u64>| {
            let id = id?;
            self.files.iter().position(|file| file.id == id)
        };
        (self.selected, self.drag_from) = (row(selected), row(dragged));
    }

    pub(super) fn stop_probes(&mut self) {
        for (_, stop) in self.probe_stops.drain() {
            stop.stop();
        }
        combine::probe_lane().cancel(self.generation, None);
        self.generation = next_combine_generation();
        self.probe_reply = None;
    }

    pub(super) fn clear_files(&mut self) -> bool {
        if self.is_busy() {
            return false;
        }
        self.probing = None;
        self.stop_probes();
        self.files.clear();
        self.selected = None;
        self.drag_from = None;
        self.announcement = None;
        self.notice = None;
        true
    }

    pub(super) fn remove_file(&mut self, index: usize) -> bool {
        if self.is_busy() || index >= self.files.len() {
            return false;
        }
        let removed = self.files.remove(index);
        if let Some(stop) = self.probe_stops.remove(&removed.id) {
            stop.stop();
        }
        combine::probe_lane().cancel(self.generation, Some(removed.id));
        self.selected = if self.files.is_empty() {
            None
        } else {
            Some(index.min(self.files.len() - 1))
        };
        true
    }

    pub(super) fn move_file(&mut self, from: usize, to: usize, strings: &Strings) -> bool {
        if self.is_busy() || from >= self.files.len() || to >= self.files.len() || from == to {
            return false;
        }
        let item = self.files.remove(from);
        let name = item.name.clone();
        self.files.insert(to, item);
        self.reordered = true;
        self.selected = Some(to);
        self.announcement = Some(
            strings
                .text("combinePdf.reorderAnnouncement")
                .replace("{name}", &name)
                .replace("{position}", &(to + 1).to_string())
                .replace("{total}", &self.files.len().to_string()),
        );
        true
    }

    #[cfg(test)]
    pub(in crate::viewport) fn file_names(&self) -> Vec<String> {
        self.files.iter().map(|f| f.name.clone()).collect()
    }
}

impl Viewer {
    #[cfg(test)]
    pub(crate) fn queue_combine_for_test(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.combine_add_paths(paths, cx);
    }

    /// The files the Combine page lists; empty without one.
    #[cfg(test)]
    pub(crate) fn combine_names_for_test(&self) -> Vec<String> {
        self.controls
            .combine_page
            .as_ref()
            .map(CombinePage::file_names)
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn run_combine_for_test(&mut self, stop: Stop) {
        self.controls.combine_page.as_mut().unwrap().running = Some((stop, Progress::new(2), 0));
    }

    pub(crate) fn is_combine_page(&self) -> bool {
        self.controls.combine_page.is_some()
    }

    pub(crate) fn combine_busy(&self) -> bool {
        self.controls
            .combine_page
            .as_ref()
            .is_some_and(|page| page.is_busy() || page.probing.is_some())
    }

    /// The combining (or finished result kept on full disk) that ends with this view.
    pub(crate) fn combine_job(&self) -> Option<Job> {
        let page = self.controls.combine_page.as_ref()?;
        if let Some((stop, _, _)) = &page.running {
            return (!stop.stopped()).then(|| Job {
                document: 0,
                kind: JobKind::Combine,
                run: stop.run(),
            });
        }
        page.kept.as_ref().map(|kept| Job {
            document: 0,
            kind: JobKind::Combine,
            run: kept.run,
        })
    }

    pub(super) fn combine_job_owner(&self) -> Option<jobs::OwnerId> {
        self.controls
            .combine_page
            .as_ref()?
            .running
            .as_ref()
            .map(|(_, _, owner)| *owner)
    }

    /// Cancels an uncommitted Combine run belonging to `owner` (called by Task Manager Stop).
    /// Returns `false` once the run has already finished or committed.
    pub(super) fn cancel_combine_for_owner(
        &mut self,
        owner: jobs::OwnerId,
        cx: &mut Context<Self>,
    ) -> bool {
        let matches = self
            .controls
            .combine_page
            .as_ref()
            .and_then(|page| page.running.as_ref())
            .is_some_and(|(_, _, run_owner)| *run_owner == owner);
        if matches {
            self.combine_cancel(cx);
        }
        matches
    }

    pub(super) fn combine_job_info(&self, strings: &Strings) -> Option<(jobs::OwnerId, String)> {
        let page = self.controls.combine_page.as_ref()?;
        let (_, _, owner) = page.running.as_ref()?;
        let first = &page.files.first()?.name;
        let label = if page.files.len() <= 1 {
            first.clone()
        } else {
            format!(
                "{first} · {}",
                strings.count("combinePdf.fileCount", page.files.len())
            )
        };
        Some((*owner, label))
    }

    pub(super) fn combine_has_kept(&self) -> bool {
        self.controls
            .combine_page
            .as_ref()
            .is_some_and(|page| page.running.is_none() && page.has_kept())
    }

    pub(crate) fn combine_running(&self) -> bool {
        self.controls
            .combine_page
            .as_ref()
            .is_some_and(|page| page.is_running())
            || self.combine_kept_action_active()
    }

    pub(super) fn combine_kept_action_active(&self) -> bool {
        self.controls
            .combine_page
            .as_ref()
            .and_then(|page| page.kept_action.as_ref())
            .is_some_and(|action| match action {
                // After Stop the worker keeps its Arc through settlement. The
                // reader can close with explicit discard even if an OS write hangs.
                KeptAction::SavingCopy(stop) | KeptAction::Retrying(stop) => !stop.stopped(),
                KeptAction::Picking => true,
            })
    }

    pub(crate) fn open_combine_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        self.controls.settings_page = None;
        self.controls.task_manager_page = None;
        if self.controls.combine_page.is_none() {
            self.controls.combine_page = Some(CombinePage::new());
        } else {
            self.resume_combine_probes(cx);
        }
        crate::application::update::combine_shown(cx);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(super) fn close_combine_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .controls
            .combine_page
            .as_ref()
            .is_some_and(CombinePage::is_busy)
        {
            return;
        }
        if self.controls.combine_page.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    pub(in crate::viewport) fn combine_add_paths(
        &mut self,
        paths: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        self.combine_add(paths, false, cx);
    }

    pub(crate) fn combine_file_size(path: &Path) -> Option<u64> {
        match combine::admit_input(path) {
            combine::InputAdmission::Admitted(size) => Some(size),
            combine::InputAdmission::Refused | combine::InputAdmission::Unknown => None,
        }
    }

    /// Already checked together off the foreground thread.
    pub(crate) fn combine_admit(&mut self, files: Vec<(PathBuf, u64)>, cx: &mut Context<Self>) {
        let page = self
            .controls
            .combine_page
            .as_mut()
            .expect("idle Combine list");
        let before = page.files.len();
        let mut probes = Vec::with_capacity(files.len());
        for (path, size) in files {
            let id = page.append(path.clone(), Some(size));
            probes.push((id, path));
        }
        page.sort_sent(before);
        self.enqueue_combine_probes(probes, cx);
        self.record(json!({"event": "combine-files", "skipped": 0}));
        cx.notify();
    }

    /// Files from outside the app: `CombinePage::add_sent`.
    pub(crate) fn combine_add_sent(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.combine_add(paths, true, cx);
    }

    fn combine_add(&mut self, paths: Vec<PathBuf>, sent: bool, cx: &mut Context<Self>) {
        let Some(page) = self.controls.combine_page.as_mut() else {
            return;
        };
        if page.is_busy() {
            return;
        }
        if page.probing.is_none()
            && paths
                .iter()
                .all(|path| crate::application::ending(path).is_some())
        {
            let strings = cx.global::<Settings>().active.strings.clone();
            let first_new_id = page.next_id;
            let skipped = if sent {
                page.add_sent(paths, &strings)
            } else {
                page.add_paths(paths, &strings)
            };
            let to_probe: Vec<(u64, PathBuf)> = page
                .files
                .iter()
                .filter(|file| file.id >= first_new_id && matches!(file.probe, ProbeState::Reading))
                .map(|file| (file.id, file.path.clone()))
                .collect();
            if !to_probe.is_empty() {
                self.enqueue_combine_probes(to_probe, cx);
            }
            self.record(json!({"event": "combine-files", "skipped": skipped}));
            cx.notify();
        } else {
            let previous = page.probing.take();
            let batch = previous.as_ref().map_or(1, |(id, _)| id + 1);
            let work = cx
                .background_executor()
                .spawn(async move { prepare(paths) });
            page.probing = Some((
                batch,
                cx.spawn(async move |this, cx| {
                    if let Some((_, task)) = previous {
                        task.await;
                    }
                    let files = work.await;
                    let _ = this.update(cx, |viewer, cx| {
                        let Some(page) = viewer.controls.combine_page.as_mut() else {
                            return;
                        };
                        if page.probing.as_ref().is_some_and(|(id, _)| *id == batch) {
                            page.probing = None;
                        }
                        let strings = cx.global::<Settings>().active.strings.clone();
                        let first_new_id = page.next_id;
                        let skipped = if sent {
                            page.add_sent_prepared(files, &strings)
                        } else {
                            page.add_prepared(files, &strings)
                        };
                        let to_probe: Vec<(u64, PathBuf)> = page
                            .files
                            .iter()
                            .filter(|file| {
                                file.id >= first_new_id && matches!(file.probe, ProbeState::Reading)
                            })
                            .map(|file| (file.id, file.path.clone()))
                            .collect();
                        if !to_probe.is_empty() {
                            viewer.enqueue_combine_probes(to_probe, cx);
                        }
                        viewer.record(json!({"event": "combine-files", "skipped": skipped}));
                        cx.notify();
                    });
                }),
            ));
            cx.notify();
        }
    }

    fn resume_combine_probes(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.controls.combine_page.as_ref() else {
            return;
        };
        if page.is_busy() || page.probe_reply.is_some() {
            return;
        }
        let pending = page
            .files
            .iter()
            .filter(|file| matches!(file.probe, ProbeState::Reading))
            .map(|file| (file.id, file.path.clone()))
            .collect();
        self.enqueue_combine_probes(pending, cx);
    }

    fn enqueue_combine_probes(&mut self, items: Vec<(u64, PathBuf)>, cx: &mut Context<Self>) {
        if items.is_empty() {
            return;
        }
        let Some(page) = self.controls.combine_page.as_mut() else {
            return;
        };
        let generation = page.generation;
        let (reply_tx, maybe_rx) = match &page.probe_reply {
            Some(tx) => (tx.clone(), None),
            None => {
                let (tx, rx) = futures::channel::mpsc::unbounded();
                page.probe_reply = Some(tx.clone());
                (tx, Some(rx))
            }
        };
        // The shared reader performs real filesystem I/O outside GPUI's test scheduler.
        #[cfg(test)]
        cx.background_executor().allow_parking();
        let lane = combine::probe_lane();
        for (id, stop) in lane.enqueue_batch(generation, items, reply_tx) {
            page.probe_stops.insert(id, stop);
        }
        if let Some(mut result_rx) = maybe_rx {
            cx.spawn(async move |this, cx| {
                use futures::StreamExt;
                while let Some(delivery) = result_rx.next().await {
                    if delivery.stop.stopped() {
                        continue;
                    }
                    let updated = this.update(cx, |viewer, cx| {
                        if let Some(page) = viewer.controls.combine_page.as_mut()
                            && page.apply_probe_delivery(
                                delivery,
                                &cx.global::<Settings>().active.strings,
                            )
                        {
                            cx.notify();
                        }
                    });
                    if updated.is_err() {
                        break;
                    }
                }
            })
            .detach();
        }
    }

    fn combine_retry_probe(&mut self, row_id: u64, cx: &mut Context<Self>) {
        if self.combine_busy() {
            return;
        }
        let retry = self.controls.combine_page.as_mut().and_then(|page| {
            let generation = page.generation;
            let file = page.files.iter_mut().find(|file| file.id == row_id)?;
            let path = file.path.clone();
            file.probe = ProbeState::Reading;
            if let Some(stop) = page.probe_stops.remove(&row_id) {
                stop.stop();
            }
            combine::probe_lane().cancel(generation, Some(row_id));
            Some((row_id, path))
        });
        if let Some(item) = retry {
            self.enqueue_combine_probes(vec![item], cx);
            cx.notify();
        }
    }

    pub(in crate::viewport) fn combine_toast(
        &self,
        tab_id: &str,
        viewer: &gpui::Entity<Viewer>,
        cx: &App,
    ) -> Option<ToastItem> {
        let notice = self.controls.combine_page.as_ref()?.notice.as_ref()?;
        let seq = notice.seq;
        let title = text(cx, "combinePdf.title");
        let weak = viewer.downgrade();
        let id = format!("viewer-combine-{tab_id}-{seq}");
        let mut item = if let Some(error_id) = &notice.error_id {
            let id_line = format!("{}: {error_id}", text(cx, "errors.runtime.errorId"));
            let description = format!("{}\n{id_line}", notice.message);
            let mut item =
                ToastItem::error(id, title.clone(), Some(description), notice.detail.clone());
            if notice.detail.is_none() {
                // Keep path-free receipt when only the error ID applies.
                item.copy_text = Some(format!("{title}\n{id_line}").into());
            }
            item
        } else {
            ToastItem::new(id, ToastTone::Warning, title).description(notice.message.clone())
        };
        let expire_weak = viewer.downgrade();
        item = item
            .on_dismiss(move |_, cx| {
                let _ = weak.update(cx, |viewer, cx| {
                    if let Some(page) = viewer.controls.combine_page.as_mut()
                        && page.notice.as_ref().is_some_and(|n| n.seq == seq)
                    {
                        page.notice = None;
                        cx.notify();
                    }
                });
            })
            .on_expire(move |cx| {
                let _ = expire_weak.update(cx, |viewer, cx| {
                    if let Some(page) = viewer.controls.combine_page.as_mut()
                        && page.notice.as_ref().is_some_and(|n| n.seq == seq)
                    {
                        page.notice = None;
                        cx.notify();
                    }
                });
            });
        Some(item)
    }

    /// Ends a held row drag; the files keep their order.
    pub(in crate::viewport) fn cancel_combine_drag(&mut self) {
        if let Some(page) = self.controls.combine_page.as_mut() {
            page.drag_from = None;
        }
    }

    pub(super) fn combine_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(page) = self.controls.combine_page.as_mut() else {
            return false;
        };
        let key = event.keystroke.key.as_str();
        let m = event.keystroke.modifiers;
        let strings = cx.global::<Settings>().active.strings.clone();
        match key {
            "escape" if !m.modified() => {
                if page.drag_from.is_some() {
                    page.drag_from = None;
                    cx.notify();
                } else if page.is_running() {
                    self.combine_cancel(cx);
                } else if !page.is_busy() && page.files.is_empty() {
                    // A chosen list has no Undo, so only the way back leaves it.
                    self.close_combine_page(window, cx);
                }
                return true;
            }
            "up" | "down" if m.alt && !page.is_busy() => {
                if let Some(row) = page.selected {
                    let target = if key == "up" {
                        row.checked_sub(1)
                    } else {
                        Some(row + 1)
                    };
                    if let Some(to) = target
                        && page.move_file(row, to, &strings)
                    {
                        cx.notify();
                        return true;
                    }
                }
            }
            "up" | "down" if !m.modified() && !page.files.is_empty() => {
                let len = page.files.len();
                let next = match page.selected {
                    None => 0,
                    Some(row) if key == "up" => row.saturating_sub(1),
                    Some(row) => (row + 1).min(len - 1),
                };
                page.selected = Some(next);
                cx.notify();
                return true;
            }
            "delete" | "backspace" if !m.modified() && !page.is_busy() => {
                if let Some(row) = page.selected
                    && page.remove_file(row)
                {
                    cx.notify();
                    return true;
                }
            }
            _ => {}
        }
        false
    }

    fn combine_pick(&mut self, cx: &mut Context<Self>) {
        if self.combine_busy() {
            return;
        }
        let response = crate::shell::picker::Files::Combine.pick(cx);
        self.controls.set_picker(true);
        cx.spawn(async move |this, cx| {
            let outcome = response.await;
            let _ = this.update(cx, |viewer, cx| {
                viewer.finish_combine_pick(outcome, cx);
            });
        })
        .detach();
    }

    fn finish_combine_pick<E: std::fmt::Display>(
        &mut self,
        outcome: Result<Result<Option<Vec<PathBuf>>, E>, futures::channel::oneshot::Canceled>,
        cx: &mut Context<Self>,
    ) {
        self.controls.set_picker(false);
        match outcome {
            Ok(Ok(Some(paths))) => self.combine_add_paths(paths, cx),
            Ok(Ok(None)) => cx.notify(),
            Ok(Err(error)) => {
                let detail = error.to_string();
                crate::app_log::error(&format!("combine file picker failed: {detail}"));
                let err = text(cx, "errors.file.open");
                if let Some(page) = self.controls.combine_page.as_mut() {
                    page.set_notice_with_detail(err, Some(detail), true);
                }
                cx.notify();
            }
            Err(_) => {
                let err = text(cx, "errors.file.open");
                if let Some(page) = self.controls.combine_page.as_mut() {
                    page.set_notice(err, true);
                }
                cx.notify();
            }
        }
    }

    fn combine_run(&mut self, cx: &mut Context<Self>) {
        // A restart for an update would stop this run and lose the list.
        if !update::accepting(cx) {
            return;
        }
        if let Some(page) = self.controls.combine_page.as_mut() {
            if page.is_busy()
                || page.probing.is_some()
                || page.files.is_empty()
                || page.has_failed_files()
            {
                return;
            }
        } else {
            return;
        }

        let store = cx.global::<session::Session>().store.clone();
        let owner = session::next_key(cx);
        let Some(page) = self.controls.combine_page.as_mut() else {
            return;
        };
        let Some(store) = store else {
            page.set_notice(text(cx, "combinePdf.combineFailed"), true);
            cx.notify();
            return;
        };
        // Stop any background header/page-count reading so Combine owns the resources alone.
        page.stop_probes();
        let stop = Stop::default();
        let rows: Vec<(u64, PathBuf, Option<u64>)> = page
            .files
            .iter()
            .map(|f| (f.id, f.path.clone(), f.size))
            .collect();
        let match_widths = page.match_widths;
        page.running = Some((stop.clone(), Progress::new(rows.len()), owner));
        page.notice = None;
        self.record(
            json!({"event": "combine-started", "files": rows.len(), "matchWidths": match_widths}),
        );
        let (reporter, events) = combine_progress::reports(cx.background_executor().clone());
        let (admitted_tx, admitted_rx) = futures::channel::oneshot::channel();
        let run = stop.clone();
        worker::run("evb-combine", move |refused| {
            let result = refused
                .map_or_else(jobs::app, Err)
                .map_err(|error| Some(Error::from(error)))
                .and_then(|supervisor| {
                    // Settle unproven rows off the UI thread before invoking Combine, without
                    // waiting for optional page counts.
                    let mut sizes = Vec::new();
                    let mut refused_ids = Vec::new();
                    let mut files = Vec::new();
                    for (id, path, known_size) in rows {
                        if stop.stopped() {
                            return Err(None);
                        }
                        if known_size.is_some_and(|size| size > 0) {
                            files.push(path);
                            continue;
                        }
                        match combine::admit_input(&path) {
                            combine::InputAdmission::Admitted(size) => {
                                sizes.push((id, size));
                                files.push(path);
                            }
                            combine::InputAdmission::Refused => {
                                refused_ids.push(id);
                            }
                            combine::InputAdmission::Unknown => {
                                files.push(path);
                            }
                        }
                    }
                    let _ = admitted_tx.send(SettledAdmission {
                        sizes,
                        refused_ids,
                        admitted_count: files.len(),
                    });
                    if files.is_empty() {
                        return Ok(CombinedOutcome::NothingAdmitted);
                    }
                    combine::combine(&supervisor, owner, &files, match_widths, &stop, &mut |at| {
                        reporter.progress(at)
                    })
                    .and_then(|combined| {
                        let name = combine::combined_name(&files);
                        adopt_combined(&store, name, combined, files, &stop)
                    })
                });
            reporter.done(result);
        });
        self.follow_combine(run, Some(admitted_rx), events, cx);
        cx.notify();
    }

    fn apply_combine_admission(&mut self, settled: SettledAdmission, cx: &mut Context<Self>) {
        let Some(page) = self.controls.combine_page.as_mut() else {
            return;
        };
        for (id, size) in settled.sizes {
            if let Some(file) = page.files.iter_mut().find(|file| file.id == id) {
                file.size = Some(size);
            }
        }
        let mut removed = 0usize;
        for id in settled.refused_ids {
            if page.remove_refused_row(id) {
                removed += 1;
            }
        }
        if let Some(running) = &mut page.running {
            running.1 = Progress::new(settled.admitted_count);
        }
        if removed > 0 {
            page.skipped += removed;
            let strings = &cx.global::<Settings>().active.strings;
            page.set_notice(
                strings.count("combinePdf.unsupportedFiles", page.skipped),
                false,
            );
            self.record(json!({
                "event": "combine-admission-skipped",
                "skipped": removed,
                "admitted": settled.admitted_count,
            }));
        }
        cx.notify();
    }

    fn follow_combine(
        &self,
        run: Stop,
        admitted: Option<futures::channel::oneshot::Receiver<SettledAdmission>>,
        mut events: impl futures::Stream<Item = Ran> + Unpin + 'static,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            use futures::StreamExt;
            if let Some(admitted_rx) = admitted
                && let Ok(settled) = admitted_rx.await
            {
                let _ = this.update(cx, |viewer, cx| {
                    if viewer.combining(&run) {
                        viewer.apply_combine_admission(settled, cx);
                    }
                });
            }
            while let Some(event) = events.next().await {
                let done = matches!(event, Ran::Done(_));
                let mut event = Some(event);
                let _ = this.update(cx, |viewer, cx| {
                    if viewer.combining(&run) {
                        viewer.combine_event(event.take().expect("one event"), cx);
                    }
                });
                // A run that was cancelled or whose page is gone opens nothing.
                if let Some(Ran::Done(Ok(unclaimed))) = event {
                    match unclaimed {
                        CombinedOutcome::Opened(unopened) => {
                            cx.background_executor()
                                .spawn(async move {
                                    let _ = unopened.edits.retire(true);
                                })
                                .detach();
                        }
                        CombinedOutcome::Kept(kept) => cx.update(|cx| kept.retire(cx)),
                        CombinedOutcome::NothingAdmitted => {}
                    }
                }
                if done {
                    return;
                }
            }
            // The worker died without a word.
            let _ = this.update(cx, |viewer, cx| {
                if viewer.combining(&run) {
                    let error = Error::new("protocol", "The combine ended without a result");
                    viewer.combine_event(Ran::Done(Err(Some(error))), cx);
                }
            });
        })
        .detach();
    }

    fn combining(&self, run: &Stop) -> bool {
        let page = self.controls.combine_page.as_ref();
        page.and_then(|page| page.running.as_ref())
            .is_some_and(|(stop, _, _)| stop.same(run))
    }

    /// The page is free again at once, with its queue as it was; the worker ends by itself.
    fn combine_cancel(&mut self, cx: &mut Context<Self>) {
        let page = self.controls.combine_page.as_mut();
        if let Some((stop, _, _)) = page.and_then(|page| page.running.take()) {
            stop.stop();
            self.record(json!({"event": "combine-cancelled"}));
            self.resume_combine_probes(cx);
            cx.notify();
        }
    }

    /// Retries storing the already finished combined PDF into the app's store without running the
    /// engine again.
    fn combine_retry_kept(&mut self, cx: &mut Context<Self>) {
        if !update::accepting(cx) {
            return;
        }
        let store = cx.global::<session::Session>().store.clone();
        let Some(page) = self.controls.combine_page.as_mut() else {
            return;
        };
        if page.kept_action.is_some() {
            return;
        }
        let Some(kept) = page.kept.as_ref() else {
            return;
        };
        let Some(store) = store else {
            page.set_notice(text(cx, "combinePdf.combineFailed"), true);
            cx.notify();
            return;
        };
        let kept = kept.clone();
        let stop = Stop::default();
        let worker = stop.clone();
        page.kept_action = Some(KeptAction::Retrying(stop.clone()));
        page.notice = None;
        self.record(json!({"event": "combine-kept-retry-started"}));
        let task = cx.background_executor().spawn(async move {
            // The store's copy is one OS call. Check before it and again before
            // handing off its committed revision. The worker owns the receipt
            // even if the user confirms closing while that call is blocked.
            let result = if worker.stopped() {
                Err(Error::new("cancelled", "Job stopped"))
            } else {
                PilotEdit::generated_in(
                    &store,
                    kept.name.clone(),
                    &kept.combined.output.path,
                    Some(kept.adoption.clone()),
                )
            };
            (kept, result)
        });
        cx.spawn(async move |this, cx| {
            let (kept, result) = task.await;
            let claimed = this.update(cx, |viewer, cx| {
                let Some(page) = viewer.controls.combine_page.as_mut() else { return false };
                if !matches!(&page.kept_action, Some(KeptAction::Retrying(active)) if active.same(&stop))
                    || !page.kept.as_ref().is_some_and(|k| k.adoption == kept.adoption) {
                    return false;
                }
                page.kept_action = None;
                if stop.stopped() {
                    // Keep the original result. Retry will recognize a completed
                    // first manifest, and Discard will retire it.
                    page.notice = None;
                    cx.notify();
                    return true;
                }
                match result {
                    Ok(edits) => {
                        viewer.open_combined_result(
                            CombinedResult {
                                edits,
                                name: kept.name.clone(),
                                pages: kept.combined.pages,
                                losses: kept.combined.losses.clone(),
                            },
                            cx,
                        );
                    }
                    Err(error) => {
                        let detail = format!("[{}] {}", error.code, error.message);
                        crate::app_log::error(&format!("combine retry failed: {detail}"));
                        let strings = &cx.global::<Settings>().active.strings;
                        let (line, toast_detail, _) = combine_failure_notice(&error, strings);
                        if let Some(page) = viewer.controls.combine_page.as_mut() {
                            page.set_notice_with_detail(line, toast_detail, true);
                        }
                        viewer.record(json!({
                            "event": "combine-kept-retry-failed",
                            "code": error.code,
                        }));
                        cx.notify();
                    }
                }
                true
            }).unwrap_or(false);
            if !claimed {
                cx.update(|cx| kept.retire(cx));
            }
        })
        .detach();
        cx.notify();
    }

    /// Prompts for a destination to save a copy of the finished combined PDF directly.
    fn combine_save_kept(&mut self, cx: &mut Context<Self>) {
        if !update::accepting(cx) || self.controls.picker {
            return;
        }
        let Some(page) = self.controls.combine_page.as_mut() else {
            return;
        };
        if page.kept_action.is_some() {
            return;
        }
        let Some(kept) = page.kept.as_ref() else {
            return;
        };
        let directory = kept
            .name
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let file_name = kept
            .name
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        page.kept_action = Some(KeptAction::Picking);
        page.notice = None;
        let response = cx.prompt_for_new_path(&directory, file_name.as_deref());
        self.controls.set_picker(true);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let chosen = response.await;
            let _ = this.update(cx, |viewer, cx| {
                viewer.finish_combine_save_kept_pick(chosen, cx);
            });
        })
        .detach();
    }

    fn finish_combine_save_kept_pick<E: std::fmt::Display>(
        &mut self,
        chosen: Result<Result<Option<PathBuf>, E>, futures::channel::oneshot::Canceled>,
        cx: &mut Context<Self>,
    ) {
        self.controls.set_picker(false);
        match chosen {
            Ok(Ok(Some(path))) => self.combine_write_kept(path, cx),
            Ok(Ok(None)) => {
                if let Some(page) = self.controls.combine_page.as_mut() {
                    page.kept_action = None;
                }
                self.record(json!({"event": "combine-kept-save-cancelled"}));
                cx.notify();
            }
            Ok(Err(error)) => {
                crate::app_log::error(&format!("combine save dialog failed: {error}"));
                let err = text(cx, "errors.export.writeFailed");
                if let Some(page) = self.controls.combine_page.as_mut() {
                    page.kept_action = None;
                    page.set_notice(err, true);
                }
                self.record(json!({"event": "combine-kept-save-failed", "code": "dialog"}));
                cx.notify();
            }
            Err(_) => {
                let err = text(cx, "errors.export.writeFailed");
                if let Some(page) = self.controls.combine_page.as_mut() {
                    page.kept_action = None;
                    page.set_notice(err, true);
                }
                self.record(json!({"event": "combine-kept-save-failed", "code": "dialog"}));
                cx.notify();
            }
        }
    }

    /// Writes the kept finished combined PDF directly to `destination` via `PdfCopy`, guarding all
    /// original inputs and keeping the scratch output intact if writing fails.
    fn combine_write_kept(&mut self, destination: PathBuf, cx: &mut Context<Self>) {
        if self.controls.combine_page.as_ref().is_none_or(|page| {
            matches!(
                page.kept_action,
                Some(KeptAction::Retrying(_) | KeptAction::SavingCopy(_))
            )
        }) {
            return;
        }
        if !update::accepting(cx) {
            if let Some(page) = self.controls.combine_page.as_mut() {
                page.kept_action = None;
            }
            return;
        }
        let strings = cx.global::<Settings>().active.strings.clone();
        let store = cx
            .global::<session::Session>()
            .store
            .as_ref()
            .map(|store| store.root().to_path_buf());
        let Some((combined, inputs, adoption)) = self
            .controls
            .combine_page
            .as_ref()
            .and_then(|page| page.kept.as_ref())
            .map(|kept| {
                (
                    Arc::clone(&kept.combined),
                    kept.inputs.clone(),
                    kept.adoption.clone(),
                )
            })
        else {
            if let Some(page) = self.controls.combine_page.as_mut() {
                page.kept_action = None;
            }
            return;
        };
        let pages = combined.pages;
        let losses = combined.losses.clone();
        let stop = Stop::default();
        let run = stop.run();
        if let Some(page) = self.controls.combine_page.as_mut() {
            page.kept_action = Some(KeptAction::SavingCopy(stop.clone()));
            page.notice = None;
        }
        let task = cx.background_executor().spawn(async move {
            let store = store.ok_or_else(|| {
                Error::new("destination", strings.text("errors.export.writeFailed"))
            })?;
            let protected: Vec<&Path> = inputs.iter().map(PathBuf::as_path).collect();
            let copy = crate::output::pdf_copy::PdfCopy::select(
                destination,
                &protected,
                &store,
                &strings,
            )?;
            copy.write_unless(&stop, &combined.output.path, &strings)
                .map(|written| written.path)
        });
        cx.spawn(async move |this, cx| {
            let written = task.await;
            let _ = this.update(cx, |viewer, cx| {
                let matching = viewer.controls.combine_page.as_ref().is_some_and(|page| {
                    matches!(&page.kept_action, Some(KeptAction::SavingCopy(stop)) if stop.run() == run)
                        && page
                            .kept
                            .as_ref()
                            .is_some_and(|kept| kept.adoption == adoption)
                });
                if !matching {
                    return;
                }
                match written {
                    Ok(saved_path) => {
                        viewer.record(json!({
                            "event": "combine-kept-saved",
                            "pages": pages,
                            "name": saved_path.file_name().unwrap_or_default().to_string_lossy(),
                        }));
                        viewer.retire_kept_combine(cx);
                        viewer.controls.combine_page = None;
                        viewer.open(saved_path, cx);
                        if !losses.is_empty() {
                            cx.emit(super::super::TabEvent::CombineLost(losses));
                        }
                        cx.notify();
                    }
                    Err(error) => {
                        viewer.record(json!({
                            "event": "combine-kept-save-failed",
                            "code": error.code,
                        }));
                        if let Some(page) = viewer.controls.combine_page.as_mut() {
                            page.kept_action = None;
                            if error.code == "cancelled" {
                                page.notice = None;
                            } else {
                                page.set_notice(error.message, true);
                            }
                        }
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn stop_kept_action(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.controls.combine_page.as_mut() else {
            return;
        };
        if let Some(KeptAction::SavingCopy(stop) | KeptAction::Retrying(stop)) = &page.kept_action {
            stop.stop();
            if matches!(page.kept_action, Some(KeptAction::Retrying(_))) {
                cx.notify();
                return;
            }
            page.set_notice(
                cx.global::<Settings>()
                    .active
                    .strings
                    .text("errors.save.publicationUncertain")
                    .to_owned(),
                true,
            );
            cx.notify();
        }
    }

    /// Discards the kept finished combined PDF, freeing its job scratch while keeping the queue
    /// and leaving all original input files untouched.
    fn combine_discard_kept(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.controls.combine_page.as_mut() else {
            return;
        };
        if page.kept_action.is_some() {
            return;
        }
        if page.kept.is_some() {
            page.notice = None;
            self.retire_kept_combine(cx);
            self.record(json!({"event": "combine-kept-discarded"}));
            cx.notify();
        }
    }

    pub(crate) fn retire_kept_combine(&mut self, cx: &mut App) {
        if let Some(page) = self.controls.combine_page.as_mut()
            && let Some(kept) = page.kept.take()
        {
            if let Some(KeptAction::Retrying(stop)) = page.kept_action.take() {
                stop.stop();
                return; // The worker settles this ID when its store call returns.
            }
            kept.retire(cx);
        }
    }

    fn open_combined_result(&mut self, pending: CombinedResult, cx: &mut Context<Self>) {
        self.record(json!({
            "event": "combined",
            "pages": pending.pages,
            "name": pending.name.file_name().unwrap_or_default().to_string_lossy(),
        }));
        let made = document::recovered(pending.name, pending.edits, Default::default(), cx);
        if let Some(page) = self.controls.combine_page.as_mut() {
            page.stop_probes();
            page.files.clear();
            page.selected = None;
            page.announcement = None;
            page.kept = None;
            page.kept_action = None;
        }
        cx.emit(super::super::TabEvent::OpenDocument {
            document: made,
            losses: pending.losses,
        });
        cx.notify();
    }

    fn combine_event(&mut self, event: Ran, cx: &mut Context<Self>) {
        match event {
            Ran::Progress(progress) => {
                if let Some(page) = self.controls.combine_page.as_mut()
                    && let Some(running) = &mut page.running
                {
                    running.1 = progress;
                }
            }
            Ran::Done(result) => {
                if let Some(page) = self.controls.combine_page.as_mut() {
                    page.running = None;
                }
                match result {
                    Ok(CombinedOutcome::Opened(pending)) => self.open_combined_result(*pending, cx),
                    Ok(CombinedOutcome::NothingAdmitted) => {}
                    Ok(CombinedOutcome::Kept(kept)) => {
                        let pages = kept.combined.pages;
                        if let Some(page) = self.controls.combine_page.as_mut() {
                            page.kept = Some(kept);
                            page.kept_action = None;
                            page.notice = None;
                        }
                        self.record(json!({
                            "event": "combine-kept",
                            "pages": pages,
                        }));
                    }
                    Err(None) => self.record(json!({"event": "combine-cancelled"})),
                    Err(Some(error)) => {
                        let detail = format!("[{}] {}", error.code, error.message);
                        crate::app_log::error(&format!("combine failed: {detail}"));
                        let strings = &cx.global::<Settings>().active.strings;
                        let (line, toast_detail, file) = combine_failure_notice(&error, strings);
                        let error_id = self.controls.combine_page.as_mut().and_then(|page| {
                            page.set_notice_with_detail(line, toast_detail, true);
                            page.notice.as_ref()?.error_id.clone()
                        });
                        self.record(json!({
                            "event": "combine-failed",
                            "code": error.code,
                            "file": file,
                            "errorId": error_id,
                        }));
                    }
                }
                self.resume_combine_probes(cx);
            }
        }
        cx.notify();
    }

    pub(super) fn combine_page_element(
        &self,
        page: &CombinePage,
        theme: Theme,
        scale: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let strings = &active.strings;
        let t = |key: &'static str| text(cx, key);
        let palette = crate::ui::contrast::palette(active.dark);
        let primary_fg: Hsla = gpui::rgba(palette.primary_fg).into();
        let primary_hover: Hsla = gpui::rgba(palette.primary_hover).into();
        let app_bg: Hsla = gpui::rgba(palette.bg).into();
        let pane_width = self.effective_pane_width(window);
        let layout = super::settings_page::start_layout(pane_width, scale);
        // Match `CombinePdfPage.vue` `@container (max-width: 991px)` and `@container (max-width: 520px)`.
        let wide_split = layout.main_width >= 992.0;
        let narrow_header = layout.main_width <= COMBINE_NARROW_WIDTH;
        let has_files = !page.files.is_empty();
        let locked = page.is_busy();
        let running = page.is_running();
        let divider = theme.border.opacity(0.6);
        let dropzone_bg = if active.dark {
            theme.elevated.blend(theme.primary.opacity(0.08))
        } else {
            app_bg.blend(theme.primary.opacity(0.04))
        };
        let dropzone_border = if active.dark {
            theme.border.blend(theme.primary.opacity(0.30))
        } else {
            theme.border.blend(theme.primary.opacity(0.22))
        };
        let panel_radius = px(6.0 * scale);
        let dashed_outline = gpui::canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                window.paint_quad(
                    gpui::outline(bounds, dropzone_border, gpui::BorderStyle::Dashed)
                        .corner_radii(gpui::Corners::all(panel_radius)),
                );
            },
        )
        .absolute()
        .inset_0();

        // Drop zone: top-aligned dashed panel when empty, 320 px left column when wide + queued,
        // and compact single-row dashed bar when queued in a <= 991 px container (matching Stable).
        let compact_dropzone = has_files && !wide_split;
        let choose_label = if has_files {
            t("combinePdf.addMore")
        } else {
            t("combinePdf.chooseFiles")
        };
        let choose_primary = !has_files;
        let choose_fg = if choose_primary {
            primary_fg
        } else {
            theme.text
        };
        let mut choose_btn = div()
            .id(if has_files {
                "combine-add-more"
            } else {
                "combine-choose-files"
            })
            .role(Role::Button)
            .aria_label(choose_label.clone())
            .flex()
            .flex_none()
            .items_center()
            .gap(px(tokens::SPACE_3XL * scale))
            .px(px(tokens::SPACE_9XL * scale))
            .py(px(tokens::SPACE_3XL * scale))
            .rounded(px(tokens::CONTROL_RADIUS))
            .border_1()
            .border_color(if choose_primary {
                theme.primary
            } else {
                theme.border
            })
            .when(choose_primary, |s| s.bg(theme.primary))
            .when(!choose_primary, |s| s.bg(app_bg))
            .text_size(px(tokens::TEXT_SIZE_BODY * scale))
            .font_weight(if choose_primary {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .text_color(choose_fg)
            .children(icon_svg("ph:folder-open", 15.0 * scale, choose_fg))
            .child(choose_label);
        if locked {
            choose_btn = choose_btn
                .opacity(tokens::OPACITY_DISABLED)
                .a11y_synthetic_children(|tree| tree.parent_node().set_disabled());
        } else {
            choose_btn = choose_btn
                .keyboard_control(theme)
                .map(|btn| {
                    if choose_primary {
                        btn.hover(move |s| s.bg(primary_hover).border_color(primary_hover))
                    } else {
                        btn.control_states(theme.raised, false)
                    }
                })
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                    viewer.combine_pick(cx);
                }));
        }

        let drop_icon_size = if compact_dropzone { 18.0 } else { 32.0 } * scale;
        let drop_copy = div()
            .flex()
            .flex_col()
            .when(compact_dropzone, |d| d.flex_1().min_w_0().items_start())
            .when(!compact_dropzone, |d| {
                d.items_center()
                    .gap(px(tokens::SPACE_MD * scale))
                    .max_w(px(if has_files { 288.0 } else { 384.0 } * scale))
            })
            .child(
                div()
                    .id("combine-drop-title")
                    .heading(2)
                    .aria_label(t("combinePdf.dropTitle"))
                    .when(!has_files, |d| {
                        d.font_family(ui::display_font(cx))
                            .text_size(px(tokens::TEXT_SIZE_DISPLAY * scale))
                            .font_weight(FontWeight::NORMAL)
                    })
                    .when(has_files, |d| {
                        d.text_size(px(tokens::TEXT_SIZE_BODY * scale))
                            .font_weight(FontWeight::SEMIBOLD)
                    })
                    .text_color(theme.strong)
                    .when(!compact_dropzone, |d| d.text_center())
                    .child(t("combinePdf.dropTitle")),
            )
            .when(!compact_dropzone, |d| {
                d.child(
                    div()
                        .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                        .text_color(theme.muted)
                        .text_center()
                        .whitespace_normal()
                        .child(t("combinePdf.dropDescription")),
                )
            });

        let drop_zone = div()
            .id("combine-dropzone")
            .debug_selector(|| "combine-dropzone".into())
            .relative()
            .flex()
            .rounded(panel_radius)
            .bg(dropzone_bg)
            .when(!has_files, |d| {
                d.flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(tokens::SPACE_12XL * scale))
                    .w_full()
                    .max_w(px(720.0 * scale))
                    .min_h(px(360.0 * scale))
                    .mx_auto()
                    .p(px(20.0 * scale))
            })
            .when(has_files && wide_split, |d| {
                d.flex_none()
                    .self_start()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(tokens::SPACE_12XL * scale))
                    .w(px(320.0 * scale))
                    .min_h(px(352.0 * scale))
                    .p(px(20.0 * scale))
            })
            .when(compact_dropzone, |d| {
                d.flex_none()
                    .flex_row()
                    .items_center()
                    .justify_start()
                    .gap(px(tokens::SPACE_7XL * scale))
                    .w_full()
                    .py(px(tokens::SPACE_5XL * scale))
                    .pl(px(tokens::SPACE_9XL * scale))
                    .pr(px(tokens::SPACE_7XL * scale))
            })
            .child(dashed_outline)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .children(icon_svg("ph:files", drop_icon_size, theme.muted)),
            )
            .child(drop_copy)
            .child(choose_btn);

        let mut body = div()
            .id("combine-page")
            .flex()
            .flex_auto()
            .min_w_0()
            .w_full()
            .gap(px(tokens::START_MAIN_GAP * scale))
            .when(!has_files, |d| {
                d.flex_col()
                    .items_center()
                    .justify_start()
                    .max_w(px(720.0 * scale))
                    .mx_auto()
            })
            .when(has_files && wide_split, |d| d.flex_row().items_stretch())
            .when(has_files && !wide_split, |d| d.flex_col().items_stretch())
            .child(drop_zone);

        if has_files {
            let file_count = page.files.len();
            let list_summary = page.list_summary(strings);
            let list_title = t("combinePdf.listTitle");
            let has_failed = page.has_failed_files();

            let small_btn = |id: &'static str, icon: &'static str, label: String, enabled: bool| {
                let mut b = div()
                    .id(id)
                    .role(Role::Button)
                    .aria_label(label.clone())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(tokens::SPACE_SM * scale))
                    .px(px(tokens::SPACE_5XL * scale))
                    .py(px(tokens::SPACE_SM * scale))
                    .rounded(px(tokens::CONTROL_RADIUS))
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                    .text_color(theme.text)
                    .children(icon_svg(icon, 13.5 * scale, theme.muted))
                    .child(label);
                if enabled {
                    b = b
                        .keyboard_control(theme)
                        .control_states(theme.raised, false)
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default());
                } else {
                    b = b
                        .opacity(tokens::OPACITY_DISABLED)
                        .a11y_synthetic_children(|tree| tree.parent_node().set_disabled());
                }
                b
            };

            let mut header_actions = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(tokens::SPACE_SM * scale));
            let clear_btn = small_btn("combine-clear", "ph:trash", t("combinePdf.clear"), !locked)
                .debug_selector(|| "combine-clear".into())
                .when(!locked, |b| {
                    b.on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                        if let Some(page) = viewer.controls.combine_page.as_mut()
                            && page.clear_files()
                        {
                            cx.notify();
                        }
                    }))
                });
            header_actions = header_actions.child(clear_btn);

            let wb_header = div()
                .flex()
                .flex_none()
                .when(narrow_header, |d| d.flex_col().items_start())
                .when(!narrow_header, |d| {
                    d.flex_wrap().items_center().justify_between()
                })
                .gap(px(tokens::SPACE_5XL * scale))
                .pt(px(tokens::SPACE_9XL * scale))
                .pb(px(tokens::SPACE_7XL * scale))
                .px(px(tokens::SPACE_9XL * scale))
                .border_b_1()
                .border_color(divider)
                .child(
                    div()
                        .id("combine-list-title")
                        .debug_selector(|| "combine-list-title".into())
                        .heading(2)
                        .aria_label(list_title.clone())
                        .font_family(ui::display_font(cx))
                        .text_size(px(tokens::TEXT_SIZE_TITLE_LG * scale))
                        .text_color(theme.strong)
                        .child(list_title.clone()),
                )
                .child(header_actions);

            let drag_tip = t("combinePdf.dragToReorder");
            let move_up_label = t("combinePdf.moveUp");
            let move_down_label = t("combinePdf.moveDown");
            let remove_label = t("combinePdf.removeFile");
            let row_inset = px(15.0 * scale);
            let bleed = ui::focus_ring_bleed(scale);
            let measured_rows = file_count.min(2);
            // A row's minimum height; the first layout replaces the guess.
            let floor = page
                .list_floor
                .unwrap_or(bleed * 2.0 + px(55.0 * scale) * measured_rows as f32);
            let list_entity = cx.entity();
            let mut list = div()
                .id("combine-file-list")
                .debug_selector(|| "combine-file-list".into())
                .role(Role::List)
                .aria_label(list_title)
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .py(bleed)
                .overflow_y_scroll()
                .track_scroll(&page.scroll);

            let list_bounds = page.scroll.bounds();
            let pointer = window.mouse_position();
            let content_y = crate::viewport::thumbnails::drag_content_y(
                pointer.y.into(),
                list_bounds.origin.y.into(),
                -f32::from(page.scroll.offset().y),
                page.scroll.max_offset().y.into(),
            );
            for (index, file) in page.files.iter().enumerate() {
                let selected = page.selected == Some(index);
                let is_dragging = page.drag_from == Some(index);
                let is_drop_target = page.drag_from.is_some()
                    && !is_dragging
                    && list_bounds.contains(&pointer)
                    && page.scroll.bounds_for_item(index).is_some_and(|row| {
                        let top = f32::from(row.origin.y - list_bounds.origin.y);
                        (top..top + f32::from(row.size.height)).contains(&content_y)
                    });
                let can_up = index > 0 && !locked;
                let can_down = index + 1 < file_count && !locked;
                let size_text = file.size.map(|bytes| format_bytes(bytes, strings));
                let meta_line = match (&file.probe, &size_text) {
                    (ProbeState::Ready(pages), Some(size)) => format!(
                        "{} · {size}",
                        strings.count("export.pageCount", *pages as usize)
                    ),
                    (ProbeState::Ready(pages), None) => {
                        strings.count("export.pageCount", *pages as usize)
                    }
                    (_, Some(size)) => size.clone(),
                    (_, None) => String::new(),
                };
                let error_reason = match &file.probe {
                    ProbeState::Failed(key) => {
                        Some(strings.text(key).replace("{name}", &file.name))
                    }
                    _ => None,
                };
                let file_id = file.id;
                let retry_btn = (!locked
                    && matches!(file.probe, ProbeState::Unknown | ProbeState::Failed(_)))
                .then(|| {
                    let label = t("combinePdf.tryAgain");
                    div()
                        .id(("combine-retry", file_id))
                        .debug_selector(move || format!("combine-retry-{index}"))
                        .role(Role::Button)
                        .aria_label(format!("{label}: {}", file.name))
                        .keyboard_control(theme)
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .h(px(26.0 * scale))
                        .px(px(tokens::SPACE_5XL * scale))
                        .rounded(px(tokens::CONTROL_RADIUS))
                        .border_1()
                        .border_color(theme.border)
                        .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text)
                        .control_states(theme.raised, false)
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                            viewer.combine_retry_probe(file_id, cx);
                        }))
                        .child(label)
                });
                let file_kind = super::view::FileTypeKind::from_name(&file.name);

                let row_icon_btn =
                    |id: (&'static str, u64), icon: &'static str, label: String, enabled: bool| {
                        let mut b = div()
                            .id(id)
                            .role(Role::Button)
                            .aria_label(label.clone())
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .size(px(26.0 * scale))
                            .rounded(px(tokens::RADIUS_SM))
                            .children(icon_svg(icon, 13.5 * scale, theme.muted))
                            .app_tooltip(label, "");
                        if enabled {
                            b = b
                                .keyboard_control(theme)
                                .control_states(theme.row, false)
                                .on_mouse_down(MouseButton::Left, |_, window, _| {
                                    window.prevent_default()
                                });
                        } else {
                            b = b
                                .opacity(tokens::OPACITY_DISABLED)
                                .a11y_synthetic_children(|tree| tree.parent_node().set_disabled());
                        }
                        b
                    };

                let up_btn = row_icon_btn(
                    ("combine-up", file.id),
                    "ph:caret-up",
                    move_up_label.clone(),
                    can_up,
                )
                .when(can_up, |b| {
                    b.on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                        let strings = cx.global::<Settings>().active.strings.clone();
                        if let Some(page) = viewer.controls.combine_page.as_mut()
                            && page.move_file(index, index - 1, &strings)
                        {
                            cx.notify();
                        }
                    }))
                });

                let down_btn = row_icon_btn(
                    ("combine-down", file.id),
                    "ph:caret-down",
                    move_down_label.clone(),
                    can_down,
                )
                .when(can_down, |b| {
                    b.on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                        let strings = cx.global::<Settings>().active.strings.clone();
                        if let Some(page) = viewer.controls.combine_page.as_mut()
                            && page.move_file(index, index + 1, &strings)
                        {
                            cx.notify();
                        }
                    }))
                });

                let remove_btn: AnyElement = if error_reason.is_some() {
                    let remove_word = t("combinePdf.remove");
                    let danger_bg = theme.error.opacity(if active.dark { 0.16 } else { 0.08 });
                    let mut b = div()
                        .id(("combine-remove", file.id))
                        .debug_selector(move || format!("combine-remove-{index}"))
                        .role(Role::Button)
                        .aria_label(format!("{remove_label}: {}", file.name))
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .h(px(26.0 * scale))
                        .px(px(tokens::SPACE_5XL * scale))
                        .rounded(px(tokens::CONTROL_RADIUS))
                        .border_1()
                        .border_color(theme.error.opacity(0.6))
                        .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.error)
                        .child(remove_word);
                    if locked {
                        b = b
                            .opacity(tokens::OPACITY_DISABLED)
                            .a11y_synthetic_children(|tree| tree.parent_node().set_disabled());
                    } else {
                        b = b
                            .keyboard_control(theme)
                            .hover(move |s| s.bg(danger_bg).border_color(theme.error))
                            .on_mouse_down(MouseButton::Left, |_, window, _| {
                                window.prevent_default()
                            })
                            .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                                if let Some(page) = viewer.controls.combine_page.as_mut()
                                    && page.remove_file(index)
                                {
                                    cx.notify();
                                }
                            }));
                    }
                    b.into_any_element()
                } else {
                    row_icon_btn(
                        ("combine-remove", file.id),
                        "ph:x",
                        remove_label.clone(),
                        !locked,
                    )
                    .debug_selector(move || format!("combine-remove-{index}"))
                    .when(!locked, |b| {
                        b.on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                            if let Some(page) = viewer.controls.combine_page.as_mut()
                                && page.remove_file(index)
                            {
                                cx.notify();
                            }
                        }))
                    })
                    .into_any_element()
                };

                let grip = div()
                    .id(("combine-drag", file.id))
                    .debug_selector(move || format!("combine-drag-{index}"))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(tokens::COMBINE_DRAG_HANDLE_WIDTH * scale))
                    .when(!locked, |d| d.cursor_grab())
                    .children(icon_svg("ph:dots-six-vertical", 14.0 * scale, theme.muted))
                    .app_tooltip(drag_tip.clone(), "")
                    .when(!locked, |d| {
                        d.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |viewer, _: &MouseDownEvent, _, cx| {
                                if let Some(page) = viewer.controls.combine_page.as_mut() {
                                    page.drag_from = Some(index);
                                    page.selected = Some(index);
                                    cx.notify();
                                }
                            }),
                        )
                    });

                let is_last = index + 1 == file_count;
                let row_aria = match (meta_line.is_empty(), &error_reason) {
                    (false, Some(reason)) => {
                        format!("{}. {} ({meta_line}) - {reason}", index + 1, file.name)
                    }
                    (true, Some(reason)) => format!("{}. {} - {reason}", index + 1, file.name),
                    (false, None) => format!("{}. {} ({meta_line})", index + 1, file.name),
                    (true, None) => format!("{}. {}", index + 1, file.name),
                };
                let row = div()
                    .id(("combine-row", file.id))
                    .debug_selector(move || format!("combine-row-{index}"))
                    .role(Role::ListItem)
                    .aria_label(SharedString::from(row_aria))
                    .flex()
                    .flex_none()
                    .when(narrow_header, |d| d.flex_wrap())
                    .items_center()
                    .min_h(px(55.0 * scale))
                    .gap(px(tokens::SPACE_7XL * scale))
                    .px(row_inset)
                    .py(px(tokens::SPACE_SM * scale))
                    .relative()
                    .when(!is_last, |s| {
                        s.child(
                            div()
                                .absolute()
                                .bottom_0()
                                .left(row_inset)
                                .right(row_inset)
                                .h(px(tokens::HAIRLINE_HEIGHT))
                                .bg(divider),
                        )
                    })
                    // The drag outline is an overlay, so it never moves the row's content.
                    .when(is_dragging || is_drop_target, |s| {
                        s.rounded(px(tokens::CONTROL_RADIUS)).child(
                            div()
                                .absolute()
                                .top_0()
                                .left_0()
                                .right_0()
                                .bottom_0()
                                .border_1()
                                .border_color(theme.primary)
                                .rounded(px(tokens::CONTROL_RADIUS)),
                        )
                    })
                    .when(is_dragging, |s| s.bg(theme.overlay).opacity(0.85))
                    .control_states(theme.raised, selected && !is_dragging)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |viewer, _: &MouseDownEvent, _, cx| {
                            if let Some(page) = viewer.controls.combine_page.as_mut() {
                                page.selected = Some(index);
                                cx.notify();
                            }
                        }),
                    )
                    .on_mouse_move(cx.listener(|viewer, event: &MouseMoveEvent, _, cx| {
                        if let Some(page) = viewer.controls.combine_page.as_mut()
                            && page.drag_from.is_some()
                        {
                            if event.pressed_button != Some(MouseButton::Left) {
                                page.drag_from = None;
                            }
                            cx.notify();
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |viewer, _: &MouseUpEvent, _, cx| {
                            let strings = cx.global::<Settings>().active.strings.clone();
                            if let Some(page) = viewer.controls.combine_page.as_mut()
                                && let Some(from) = page.drag_from.take()
                            {
                                let _ = page.move_file(from, index, &strings);
                                cx.notify();
                            }
                        }),
                    )
                    .child(grip)
                    .child(
                        div()
                            .flex_none()
                            .w(px(if narrow_header { 24.0 } else { 32.0 } * scale))
                            .text_center()
                            .text_size(px(tokens::TEXT_SIZE_META * scale))
                            .text_color(theme.muted)
                            .child((index + 1).to_string()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .w(px(if narrow_header { 28.0 } else { 32.0 } * scale))
                            .child(super::view::file_type_icon(
                                file_kind,
                                active.dark,
                                scale * 0.82,
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.0 * scale))
                            .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(tokens::TEXT_SIZE_BODY * scale))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.text)
                                    .child(file.name.clone()),
                            )
                            .when(!meta_line.is_empty(), |el| {
                                el.child(
                                    div()
                                        .debug_selector(move || format!("combine-row-meta-{index}"))
                                        .text_size(px(tokens::TEXT_SIZE_META * scale))
                                        .text_color(theme.muted)
                                        .child(meta_line),
                                )
                            })
                            .when_some(error_reason, |el, reason| {
                                el.child(
                                    div()
                                        .debug_selector(move || {
                                            format!("combine-row-error-{index}")
                                        })
                                        .text_size(px(tokens::TEXT_SIZE_META * scale))
                                        .text_color(theme.error)
                                        .whitespace_normal()
                                        .child(reason),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .when(narrow_header, |d| d.w_full().justify_end())
                            .gap(px(2.0 * scale))
                            .children(retry_btn)
                            .child(up_btn)
                            .child(down_btn)
                            .child(remove_btn),
                    );
                list = list.child(row);
            }

            // Foot of the list: total files and total pages once known.
            let list_summary_el = div()
                .id("combine-list-summary")
                .debug_selector(|| "combine-list-summary".into())
                .flex_none()
                .px(px(tokens::SPACE_9XL * scale))
                .py(px(tokens::SPACE_SM * scale))
                .border_t_1()
                .border_color(divider)
                .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                .text_color(theme.muted)
                .child(list_summary);

            // Progress bar (only while combining).
            let progress_el = page.running.as_ref().map(|(_, progress, _)| {
                let detail = progress.line(strings);
                div()
                    .id("combine-progress")
                    .message(
                        Voice::Quiet,
                        format!("{} {detail}", t("combinePdf.progressTitle")),
                    )
                    .flex()
                    .flex_none()
                    .flex_col()
                    .gap(px(tokens::SPACE_SM * scale))
                    .px(px(tokens::SPACE_9XL * scale))
                    .py(px(tokens::SPACE_5XL * scale))
                    .border_t_1()
                    .border_color(divider)
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .gap(px(tokens::SPACE_LG * scale))
                            .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                            .text_color(theme.text)
                            .child(div().flex_none().child(t("combinePdf.progressTitle")))
                            // One line whatever the numbers and the language: the row keeps its height.
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(theme.muted)
                                    .child(detail),
                            ),
                    )
                    .child(
                        ui::ProgressBar::new("combine-progress-bar", t("combinePdf.progressTitle"))
                            .value(progress.fraction()),
                    )
            });

            // Kept finished PDF notice when storing into the app's own data folder was refused.
            let kept_el = page.kept.as_ref().map(|kept| {
                let busy = page.kept_action.is_some();
                let title = t("combinePdf.keptTitle");
                let message = strings.finished_pdf(&kept.folder, kept.size_bytes);
                let retry_label = t("common.retry");
                let copying = match &page.kept_action {
                    Some(KeptAction::SavingCopy(stop) | KeptAction::Retrying(stop)) => {
                        Some(stop.stopped())
                    }
                    _ => None,
                };
                let (save_id, save_as_label) = match copying {
                    Some(false) => ("combine-kept-stop", t("assistant.stop")),
                    Some(true) => ("combine-kept-stop", t("assistant.stopping")),
                    None => ("combine-kept-save-as", t("toolbar.saveAs")),
                };
                let discard_label = t("combinePdf.discardPending");

                let mut retry_btn = div()
                    .id("combine-kept-retry")
                    .debug_selector(|| "combine-kept-retry".into())
                    .role(Role::Button)
                    .aria_label(retry_label.clone())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(tokens::SPACE_SM * scale))
                    .px(px(tokens::SPACE_9XL * scale))
                    .py(px(tokens::SPACE_3XL * scale))
                    .rounded(px(tokens::CONTROL_RADIUS))
                    .bg(theme.primary)
                    .text_size(px(tokens::TEXT_SIZE_BODY * scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(primary_fg)
                    .child(retry_label);
                if busy {
                    retry_btn = retry_btn
                        .opacity(tokens::OPACITY_DISABLED)
                        .a11y_synthetic_children(|tree| tree.parent_node().set_disabled());
                } else {
                    retry_btn = retry_btn
                        .keyboard_control(theme)
                        .hover(move |s| s.bg(primary_hover))
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                            viewer.combine_retry_kept(cx);
                        }));
                }

                let mut save_as_btn = div()
                    .id(save_id)
                    .debug_selector(move || save_id.into())
                    .role(Role::Button)
                    .aria_label(save_as_label.clone())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(tokens::SPACE_SM * scale))
                    .px(px(tokens::SPACE_9XL * scale))
                    .py(px(tokens::SPACE_3XL * scale - 1.))
                    .rounded(px(tokens::CONTROL_RADIUS))
                    .border_1()
                    .border_color(theme.border)
                    .text_size(px(tokens::TEXT_SIZE_BODY * scale))
                    .text_color(theme.text)
                    .child(save_as_label);
                if busy && copying != Some(false) {
                    save_as_btn = save_as_btn
                        .opacity(tokens::OPACITY_DISABLED)
                        .a11y_synthetic_children(|tree| tree.parent_node().set_disabled());
                } else {
                    save_as_btn = save_as_btn
                        .keyboard_control(theme)
                        .control_states(theme.raised, false)
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                            if copying.is_some() {
                                viewer.stop_kept_action(cx);
                            } else {
                                viewer.combine_save_kept(cx);
                            }
                        }));
                }

                let mut discard_btn = div()
                    .id("combine-kept-discard")
                    .debug_selector(|| "combine-kept-discard".into())
                    .role(Role::Button)
                    .aria_label(discard_label.clone())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(tokens::SPACE_SM * scale))
                    .px(px(tokens::SPACE_5XL * scale))
                    .py(px(tokens::SPACE_3XL * scale))
                    .rounded(px(tokens::CONTROL_RADIUS))
                    .text_size(px(tokens::TEXT_SIZE_BODY * scale))
                    .text_color(theme.muted)
                    .child(discard_label);
                if busy {
                    discard_btn = discard_btn
                        .opacity(tokens::OPACITY_DISABLED)
                        .a11y_synthetic_children(|tree| tree.parent_node().set_disabled());
                } else {
                    discard_btn = discard_btn
                        .keyboard_control(theme)
                        .control_states(theme.raised.lifting(theme.text), false)
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                            viewer.combine_discard_kept(cx);
                        }));
                }

                let spoken = format!("{title}. {message}");
                div()
                    .id("combine-kept")
                    .debug_selector(|| "combine-kept".into())
                    .role(Role::Region)
                    .aria_label(title.clone())
                    .flex()
                    .flex_none()
                    .flex_col()
                    .gap(px(tokens::SPACE_3XL * scale))
                    .px(px(tokens::SPACE_9XL * scale))
                    .py(px(tokens::SPACE_5XL * scale))
                    .border_t_1()
                    .border_color(theme.border.blend(theme.error.opacity(0.35)))
                    .bg(app_bg.blend(theme.error.opacity(0.06)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(tokens::SPACE_SM * scale))
                            .text_size(px(tokens::TEXT_SIZE_BODY * scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.text)
                            .children(icon_svg("ph:warning-circle", 16.0 * scale, theme.error))
                            .child(title),
                    )
                    .child(
                        div()
                            .id("combine-kept-message")
                            .message(Voice::Alert, spoken)
                            .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                            .text_color(theme.muted)
                            .whitespace_normal()
                            .child(message),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(tokens::SPACE_3XL * scale))
                            .child(retry_btn)
                            .child(save_as_btn)
                            .child(discard_btn),
                    )
            });

            // Options row (`CombinePdfOptions.vue`): real `ui::Switch` with hint.
            let entity = cx.entity();
            let options_el = div()
                .id("combine-options")
                .flex_none()
                .px(px(tokens::SPACE_9XL * scale))
                .py(px(tokens::SPACE_5XL * scale))
                .border_t_1()
                .border_color(divider)
                .child(
                    ui::Switch::new("combine-match-widths", page.match_widths)
                        .size(SwitchSize::Sm)
                        .label(t("combinePdf.matchImagePageWidths"))
                        .description(t("combinePdf.matchImagePageWidthsHint"))
                        .disabled(locked)
                        .on_change(move |checked, _, cx| {
                            entity.update(cx, |viewer, cx| {
                                if let Some(page) = viewer.controls.combine_page.as_mut() {
                                    page.match_widths = checked;
                                    cx.notify();
                                }
                            });
                        }),
                );

            // Footer: output hint + Cancel (when running) + Primary Combine action.
            let primary_label = if running {
                t("combinePdf.combining")
            } else {
                strings.count("combinePdf.combineCountAction", file_count)
            };
            let mut primary_btn = div()
                .id("combine-submit")
                .debug_selector(|| "combine-submit".into())
                .role(Role::Button)
                .aria_label(primary_label.clone())
                .flex()
                .flex_none()
                .items_center()
                .gap(px(tokens::SPACE_3XL * scale))
                .px(px(tokens::SPACE_9XL * scale))
                .py(px(tokens::SPACE_3XL * scale))
                .rounded(px(tokens::CONTROL_RADIUS))
                .bg(theme.primary)
                .text_size(px(tokens::TEXT_SIZE_BODY * scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(primary_fg)
                // `combine-progress` owns the single combining progress mark; keep the disabled button static.
                .children(icon_svg("ph:stack-plus", 15.0 * scale, primary_fg))
                .child(primary_label);
            if locked || has_failed || page.probing.is_some() {
                primary_btn = primary_btn
                    .opacity(tokens::OPACITY_DISABLED)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled());
            } else {
                primary_btn = primary_btn
                    .keyboard_control(theme)
                    .hover(move |s| s.bg(primary_hover))
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                        viewer.combine_run(cx);
                    }));
            }

            let cancel_btn = running.then(|| {
                let label = t("common.cancel");
                div()
                    .id("combine-cancel")
                    .debug_selector(|| "combine-cancel".into())
                    .role(Role::Button)
                    .aria_label(label.clone())
                    .keyboard_control(theme)
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(tokens::SPACE_SM * scale))
                    .px(px(tokens::SPACE_9XL * scale))
                    // Less its border, so the footer keeps its height when this comes and goes.
                    .py(px(tokens::SPACE_3XL * scale - 1.))
                    .rounded(px(tokens::CONTROL_RADIUS))
                    .border_1()
                    .border_color(theme.border)
                    .text_size(px(tokens::TEXT_SIZE_BODY * scale))
                    .text_color(theme.text)
                    .control_states(theme.raised, false)
                    .children(icon_svg("ph:x", 14.0 * scale, theme.text))
                    .child(label)
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                        viewer.combine_cancel(cx);
                    }))
            });

            let footer = div()
                .flex()
                .flex_none()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(tokens::SPACE_7XL * scale))
                .px(px(tokens::SPACE_9XL * scale))
                .py(px(tokens::SPACE_5XL * scale))
                .border_t_1()
                .border_color(divider)
                .child(
                    div()
                        .flex_1()
                        .min_w(px(180.0 * scale))
                        .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                        .text_color(theme.muted)
                        .whitespace_normal()
                        .child(t("combinePdf.outputHint")),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(tokens::SPACE_3XL * scale))
                        .children(cancel_btn)
                        .child(primary_btn),
                );

            let workbench = div()
                .on_children_prepainted(move |_, _, cx| {
                    // The list's ScrollHandle owns the prepainted row bounds.
                    // Read them after its layout, rather than guessing a height.
                    list_entity.update(cx, |viewer, cx| {
                        let Some(page) = viewer.controls.combine_page.as_mut() else {
                            return;
                        };
                        let Some(height) =
                            (0..measured_rows).try_fold(bleed * 2.0, |height, index| {
                                page.scroll
                                    .bounds_for_item(index)
                                    .map(|row| height + row.size.height)
                            })
                        else {
                            return;
                        };
                        if page.list_floor != Some(height) {
                            page.list_floor = Some(height);
                            // GPUI ignores a notify during layout.
                            let viewer = cx.entity();
                            cx.defer(move |cx| viewer.update(cx, |_, cx| cx.notify()));
                        }
                    });
                })
                .id("combine-workbench")
                .debug_selector(|| "combine-workbench".into())
                .flex()
                .flex_col()
                .flex_auto()
                .min_w_0()
                .bg(app_bg)
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|viewer, _: &MouseUpEvent, _, cx| {
                        if let Some(page) = viewer.controls.combine_page.as_mut()
                            && page.drag_from.is_some()
                        {
                            page.drag_from = None;
                            cx.notify();
                        }
                    }),
                )
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(|viewer, _: &MouseUpEvent, _, cx| {
                        if let Some(page) = viewer.controls.combine_page.as_mut()
                            && page.drag_from.is_some()
                        {
                            page.drag_from = None;
                            cx.notify();
                        }
                    }),
                )
                .child(wb_header)
                .children(page.announcement.as_ref().map(|msg| {
                    div()
                        .id("combine-reorder-status")
                        .message(Voice::Status, msg.clone())
                        .h(px(0.0))
                        .overflow_hidden()
                }))
                .child(ui::nested_vertical_wheel(
                    "combine-list-wheel",
                    &page.scroll,
                    // The bar sits beside the list: as its child it would add the
                    // list's padding to the content and always show.
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .flex_auto()
                        .h(floor)
                        .min_h(floor)
                        .child(list)
                        .vertical_scrollbar(&page.scroll),
                ))
                .child(list_summary_el)
                .children(progress_el)
                .children(kept_el)
                .child(options_el)
                .child(footer);

            body = body.child(workbench);
        }

        let main = div()
            .id("combine-main")
            .flex()
            .flex_col()
            .flex_auto()
            .min_w_0()
            .gap(px(tokens::SPACE_7XL * scale))
            .child(body)
            .into_any_element();

        self.start_shell(StartRailSection::Combine, main, window, cx)
    }
}

fn adopt_combined(
    store: &crate::store::Store,
    name: PathBuf,
    combined: combine::Combined,
    inputs: Vec<PathBuf>,
    stop: &Stop,
) -> Result<CombinedOutcome, Option<Error>> {
    let adoption = format!(
        "{}{}",
        combine::ADOPTION_PREFIX,
        crate::store::fsio::random_uuid()
    );
    match PilotEdit::generated_in(
        store,
        name.clone(),
        &combined.output.path,
        Some(adoption.clone()),
    ) {
        Ok(edits) => {
            // A Cancel that came while the result was being kept still wins: nothing opens.
            if stop.stopped() {
                let _ = edits.retire(true);
                return Err(None);
            }
            Ok(CombinedOutcome::Opened(Box::new(CombinedResult {
                edits,
                name,
                pages: combined.pages,
                losses: combined.losses,
            })))
        }
        Err(error) => {
            // Even a cancelled run must hand back its adoption ID for settlement.
            if crate::pilot_edit::is_storage_refusal(&error) {
                let size_bytes = std::fs::metadata(&combined.output.path)
                    .ok()
                    .map(|meta| meta.len())
                    .filter(|&len| len > 0);
                let folder = match error.user_reason {
                    Some(crate::engine::UserReason::AppDiskFull(folder)) => folder,
                    _ => store.root().to_path_buf(),
                };
                return Ok(CombinedOutcome::Kept(KeptCombined {
                    adoption,
                    combined: Arc::new(combined),
                    name,
                    folder,
                    size_bytes,
                    inputs,
                    run: Stop::default().run(),
                }));
            }
            Err(Some(error))
        }
    }
}

fn combine_failure_notice(
    error: &Error,
    strings: &crate::shell::catalog::Strings,
) -> (String, Option<String>, Option<String>) {
    let detail = format!("[{}] {}", error.code, error.message);
    let input = combine::input_failure(error);
    let file = input
        .as_ref()
        .map(|failure| strings.file_page(&failure.name, failure.page));
    // The input label may itself contain an OS error number.
    if input.is_none()
        && error.code != "online-only"
        && let Some(key) = crate::shell::catalog::disk_full_key(error)
    {
        return (strings.text(key).to_owned(), Some(detail), None);
    }
    if error.code == "online-only-part" {
        return (
            strings.text("errors.file.partDownloadFailed").to_owned(),
            Some(detail),
            None,
        );
    }
    if error.code == "online-only" {
        let file = file.or_else(|| (!error.message.is_empty()).then(|| error.message.clone()));
        let text = strings.text("errors.file.onlineOnly");
        let line = match &file {
            Some(name) => format!("{name}: {text}"),
            None => text.to_owned(),
        };
        return (line, input.is_none().then_some(detail), file);
    }
    let failed = strings.text("combinePdf.combineFailed");
    let size = (error.code == "too-large").then(|| {
        input
            .as_ref()
            .map_or(error.message.as_str(), |failure| failure.detail.as_str())
    });
    // A named file says enough. Keep names and paths out of the receipt.
    let toast_detail = file.is_none().then_some(detail);
    let reason = size
        .map(|size| strings.size_refusal(size, "combinePdf.combineFailed"))
        .filter(|reason| *reason != failed);
    let line = match (&file, reason) {
        (Some(file), Some(reason)) => format!("{failed} {file}: {reason}"),
        (Some(file), None) => format!("{failed} {file}"),
        (None, Some(reason)) => format!("{failed} {reason}"),
        (None, None) => failed.to_owned(),
    };
    (line, toast_detail, file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_moved_page_keeps_its_notice_and_the_next_one_is_new() {
        let mut page = CombinePage::new();
        page.set_notice("first".into(), true);
        let mut moved = page.moved();
        assert_eq!(moved.notice, page.notice);
        moved.set_notice("second".into(), false);
        assert_ne!(
            moved.notice.as_ref().map(|notice| notice.seq),
            page.notice.as_ref().map(|notice| notice.seq)
        );
    }

    #[test]
    fn active_run_remains_the_only_queue_mutation_guard() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("a.pdf");
        let second = root.path().join("b.pdf");
        std::fs::write(&first, b"synthetic PDF").unwrap();
        std::fs::write(&second, b"synthetic PDF").unwrap();
        let strings = Strings::default();
        let mut page = CombinePage::new();
        page.add_prepared(prepare(vec![first.clone(), second]), &strings);
        let stop = Stop::default();
        page.running = Some((stop.clone(), Progress::new(2), 0));
        assert!(page.is_busy());
        page.add_prepared(prepare(vec![first]), &strings);
        assert!(!page.move_file(0, 1, &strings));
        assert!(!page.clear_files());
        assert!(!page.remove_file(0));
        page.stop();
        assert!(stop.stopped());
        assert_eq!(page.file_names(), ["a.pdf", "b.pdf"]);
        page.running = None;
        assert!(!page.is_busy());
        assert!(page.move_file(0, 1, &strings));
        assert_eq!(page.file_names(), ["b.pdf", "a.pdf"]);
        assert!(page.clear_files());
    }

    #[test]
    fn sent_pictures_go_by_name_until_the_user_moves_a_row() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, b"picture").unwrap();
            vec![path]
        };
        let strings = Strings::default();
        let mut page = CombinePage::new();
        page.add_sent_prepared(prepare(file("scan 10.png")), &strings);
        page.add_prepared(prepare(file("cover.pdf")), &strings);
        page.add_sent_prepared(prepare(file("scan 2.png")), &strings);
        page.drag_from = Some(0);
        page.add_sent_prepared(prepare(file("Scan 1.png")), &strings);
        page.add_sent_prepared(prepare(file("scan.png")), &strings);
        assert_eq!(
            page.file_names(),
            [
                "scan.png",
                "cover.pdf",
                "Scan 1.png",
                "scan 2.png",
                "scan 10.png"
            ],
            "the file added by hand stays the second"
        );
        assert_eq!(page.selected, Some(4), "the same file stays chosen");
        assert_eq!(page.drag_from, Some(3), "the same file is dragged");

        assert!(page.move_file(4, 0, &strings));
        page.add_sent_prepared(prepare(file("scan 3.png")), &strings);
        assert_eq!(page.files[0].name, "scan 10.png");
        assert_eq!(page.files[5].name, "scan 3.png");

        assert!(page.clear_files());
        page.add_sent_prepared(prepare(file("b.png")), &strings);
        page.add_sent_prepared(prepare(file("a.png")), &strings);
        assert_eq!(page.file_names(), ["a.png", "b.png"]);
    }

    #[test]
    fn a_moved_page_keeps_the_order_the_user_chose() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, b"picture").unwrap();
            vec![path]
        };
        let strings = Strings::default();
        let mut page = CombinePage::new();
        page.add_sent_prepared(prepare(file("a.png")), &strings);
        page.add_sent_prepared(prepare(file("b.png")), &strings);
        assert!(page.move_file(1, 0, &strings));
        let mut moved = page.moved();
        moved.add_sent_prepared(prepare(file("c.png")), &strings);
        assert_eq!(moved.file_names(), ["b.png", "a.png", "c.png"]);
    }

    #[test]
    fn natural_order_compares_numbers_of_any_length() {
        let sorted = [
            "",
            "1",
            "2",
            "007",
            "10",
            "99999999999999999999998",
            "99999999999999999999999",
            "a",
            "A1b2",
            "a1b10",
            "a01c",
            "ж",
        ];
        for (i, a) in sorted.iter().enumerate() {
            for (j, b) in sorted.iter().enumerate() {
                assert_eq!(natural(a, b), i.cmp(&j), "{a:?} {b:?}");
            }
        }
        assert_eq!(natural("01", "1"), Ordering::Equal);
    }

    #[test]
    fn combine_queue_adds_filters_reorders_removes_and_clears() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.pdf");
        let b = dir.path().join("b.jp2");
        let missing = dir.path().join("not-on-disk-yet.pdf");
        let unsupported = dir.path().join("notes.txt");
        std::fs::write(&a, b"%PDF-1.4\n").unwrap();
        std::fs::write(&b, b"pngbytes").unwrap();
        std::fs::write(&unsupported, b"hello").unwrap();

        let strings = Strings::default();
        let mut page = CombinePage::new();
        assert!(page.files.is_empty());

        // `add_paths` must never read file metadata synchronously on the UI thread:
        // only unsupported extensions are skipped here; size starts as `None`.
        let skipped = page.add_paths(vec![a, b, missing, unsupported], &strings);
        assert_eq!(
            skipped, 1,
            "only unsupported extensions are skipped synchronously"
        );
        assert_eq!(
            page.file_names(),
            vec!["a.pdf", "b.jp2", "not-on-disk-yet.pdf"]
        );
        assert!(page.files.iter().all(|f| f.size.is_none()));
        assert!(!page.files[0].is_image);
        assert!(page.files[1].is_image);
        assert!(
            page.notice.is_some(),
            "skipped files produce warning notice"
        );

        // Reorder and announce.
        assert!(page.move_file(1, 0, &strings));
        assert_eq!(
            page.file_names(),
            vec!["b.jp2", "a.pdf", "not-on-disk-yet.pdf"]
        );
        assert!(
            page.announcement
                .as_deref()
                .is_some_and(|s| s.contains("b.jp2") && s.contains('1')),
            "reorder updates polite status announcement"
        );

        // Remove and clear.
        assert!(page.remove_file(0));
        assert_eq!(page.file_names(), vec!["a.pdf", "not-on-disk-yet.pdf"]);
        assert!(page.clear_files());
        assert!(page.files.is_empty());
    }

    #[test]
    fn combine_refuses_unreadable_and_empty_rows_and_keeps_selection() {
        let strings = Strings::default();
        let mut page = CombinePage::new();
        page.add_paths(
            ["empty.pdf", "missing.pdf", "a.pdf", "b.jp2", "notes.txt"]
                .map(PathBuf::from)
                .into(),
            &strings,
        );
        page.selected = Some(2);
        for (size, status) in [
            (Some(0), combine::ProbeStatus::Unknown),
            (None, combine::ProbeStatus::Unavailable),
        ] {
            let row_id = page.files[0].id;
            let stop = Stop::default();
            page.probe_stops.insert(row_id, stop.clone());
            assert!(page.apply_probe_delivery(
                combine::ProbeDelivery {
                    generation: page.generation,
                    row_id,
                    stop,
                    outcome: combine::ProbeOutcome { size, status }
                },
                &strings
            ));
        }
        assert_eq!(page.file_names(), ["a.pdf", "b.jp2"]);
        assert_eq!(page.selected, Some(0));
        assert_eq!(page.skipped, 3);
    }

    #[test]
    fn combine_ignores_sizes_read_for_a_page_since_closed() {
        let strings = Strings::default();
        let mut closed = CombinePage::new();
        closed.add_paths(vec![PathBuf::from("/local/full.pdf")], &strings);
        let mut page = CombinePage::new();
        page.add_paths(vec![PathBuf::from("/local/full.pdf")], &strings);
        let stop = Stop::default();
        page.probe_stops.insert(page.files[0].id, stop.clone());
        assert!(!page.apply_probe_delivery(
            combine::ProbeDelivery {
                generation: closed.generation,
                row_id: closed.files[0].id,
                stop,
                outcome: combine::ProbeOutcome {
                    size: Some(0),
                    status: combine::ProbeStatus::Unknown
                },
            },
            &strings
        ));
        assert_eq!(page.file_names(), ["full.pdf"]);
        assert_eq!(page.files[0].size, None);
    }

    #[gpui::test]
    fn combine_reads_sizes_after_the_rows_appear(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("combine-sizes", cx);
        std::fs::write(dir.join("sent.pdf"), [0; 42]).unwrap();
        let (full, empty) = (dir.join("full.pdf"), dir.join("empty.pdf"));
        std::fs::write(&full, b"%PDF-1.4\n").unwrap();
        std::fs::write(&empty, b"").unwrap();
        let rows = |viewer: &Viewer| {
            let page = viewer.controls.combine_page.as_ref().unwrap();
            let rows: Vec<_> = page
                .files
                .iter()
                .map(|f| (f.name.clone(), f.size))
                .collect();
            (rows, page.notice.is_some())
        };
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.document = None;
                viewer.status = crate::viewport::Status::Empty;
                viewer.open_combine_page(window, cx);
                viewer.combine_add_paths(vec![full, empty], cx);
                let unread = vec![
                    ("full.pdf".to_owned(), None),
                    ("empty.pdf".to_owned(), None),
                ];
                assert_eq!(
                    rows(viewer),
                    (unread, false),
                    "nothing is read on this thread"
                );
                // A handover can arrive while the previous drop is still being sized.
                viewer.combine_admit(vec![(dir.join("sent.pdf"), 42)], cx);
                assert_eq!(rows(viewer).0.last().unwrap().1, Some(42));
            });
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while view.read_with(cx, |viewer, _| {
            !viewer
                .controls
                .combine_page
                .as_ref()
                .unwrap()
                .probe_stops
                .is_empty()
        }) {
            cx.run_until_parked();
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        cx.run_until_parked();
        view.read_with(cx, |viewer, _| {
            let read = vec![
                ("full.pdf".to_owned(), Some(9)),
                ("sent.pdf".to_owned(), Some(42)),
            ];
            assert_eq!(rows(viewer), (read, true));
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn refused_thread_fails_the_combine_and_keeps_the_queue(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("combine-refused", cx);
        let input = dir.join("one.pdf");
        std::fs::write(&input, b"%PDF-1.4\n").unwrap();
        let store = crate::store::Store::open(&dir.join("profile")).unwrap();
        cx.update(|window, cx| {
            cx.global_mut::<session::Session>().store = Some(store);
            view.update(cx, |viewer, cx| {
                viewer.document = None;
                viewer.status = crate::viewport::Status::Empty;
                viewer.open_combine_page(window, cx);
                viewer.combine_add_paths(vec![input], cx);
                worker::refusal::during(|| viewer.combine_run(cx));
                assert!(viewer.combine_running());
            });
        });
        cx.run_until_parked();
        view.read_with(cx, |viewer, _| {
            let page = viewer.controls.combine_page.as_ref().unwrap();
            assert!(!page.is_busy());
            assert_eq!(page.file_names(), ["one.pdf"]);
            let notice = page.notice.as_ref().unwrap();
            assert!(notice.error_id.is_some() && notice.detail.is_some());
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn unnamed_files_keep_drop_order_and_clear_cancels_pending_additions(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("combine-unnamed", cx);
        let photo = dir.join("photo");
        let document = dir.join("next.pdf");
        std::fs::write(&photo, b"\xff\xd8\xff\xe0").unwrap();
        std::fs::write(&document, b"%PDF-1.7").unwrap();
        view.update_in(cx, |viewer, window, cx| {
            viewer.open_combine_page(window, cx);
            viewer.combine_add_paths(vec![photo.clone()], cx);
            viewer.combine_add_paths(vec![document], cx);
        });
        cx.run_until_parked();
        view.update(cx, |viewer, cx| {
            assert_eq!(viewer.combine_names_for_test(), ["photo", "next.pdf"]);
            viewer.combine_add_paths(vec![photo], cx);
            assert!(viewer.controls.combine_page.as_mut().unwrap().clear_files());
        });
        cx.run_until_parked();
        assert!(view.read_with(cx, |viewer, _| viewer.combine_names_for_test().is_empty()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn combine_failure_keeps_queue_and_offers_a_path_free_receipt(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("combine-failure", cx);
        let input = dir.join("broken.pdf");
        std::fs::write(&input, b"%PDF-1.4\n").unwrap();

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.document = None;
                viewer.status = crate::viewport::Status::Empty;
                viewer.open_combine_page(window, cx);
                viewer.combine_add_paths(vec![input.clone()], cx);
                let failure = |name: &str, detail: &str| {
                    let failure = json!({"input": 0, "name": name, "page": null, "detail": detail});
                    format!("EVB_COMBINE_INPUT\n{failure}")
                };
                let message = failure("broken.pdf", &format!("cannot read {}", input.display()));
                viewer.combine_event(
                    Ran::Done(Err(Some(Error::new("native-failure", message)))),
                    cx,
                );

                let page = viewer.controls.combine_page.as_ref().unwrap();
                assert_eq!(page.file_names(), vec!["broken.pdf"]);
                let toast = viewer.combine_toast("test", &view, cx).unwrap();
                assert_eq!(toast.tone, ToastTone::Error);
                let description = toast.description.unwrap();
                let copy = toast.copy_text.expect("Copy details must be available");
                let id_line = description.lines().last().unwrap();
                assert!(id_line.starts_with("Error ID: "));
                assert!(copy.ends_with(id_line));
                assert!(!copy.contains("broken.pdf"));
                assert!(!copy.contains(&*dir.to_string_lossy()));

                let huge = "PNG dimensions are too large: 24000x24000 exceeds the 512000000 px limit";
                for (code, message, name) in [
                    ("too-large", huge.to_owned(), ""),
                    ("too-large", failure("huge.png", huge), "\u{2068}huge.png\u{2069}: "),
                ] {
                    viewer.combine_event(
                        Ran::Done(Err(Some(Error::new(code, message)))),
                        cx,
                    );
                    let toast = viewer.combine_toast("test", &view, cx).unwrap();
                    let wanted = format!("The files could not be combined. {name}The image is 24000×24000 pixels (576 MP). The limit is 512 MP.");
                    assert!(toast.description.unwrap().starts_with(&wanted));
                }
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Without a store a run ends at once with a notice, so the notice tells that it started.
    #[gpui::test]
    fn combine_waits_while_an_update_restarts_the_app(cx: &mut gpui::TestAppContext) {
        use crate::application::update::StateSummary;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("one.pdf");
        std::fs::write(&file, b"%PDF-1.4\n").unwrap();
        crate::viewport::tab::tests::with_reader(cx, |viewer, window, cx| {
            let version = String::from("0.1.638");
            let held = StateSummary::Held {
                version: version.clone(),
                refusal: false,
            };
            update::test_support::install_mock(held, cx);
            viewer.open_combine_page(window, cx);
            viewer.combine_add_paths(vec![file.clone()], cx);
            let page = |viewer: &Viewer| {
                let page = viewer.controls.combine_page.as_ref().unwrap();
                (page.is_running(), page.notice.is_some(), page.files.len())
            };

            viewer.combine_run(cx);
            assert_eq!(page(viewer), (false, false, 1));

            update::test_support::set_state(StateSummary::Ready { version }, cx);
            viewer.combine_run(cx);
            assert_eq!(page(viewer), (false, true, 1));
        });
    }

    #[gpui::test]
    fn combine_page_renders_empty_and_queued_states_without_modal_dialog(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let f1 = dir.path().join("one.pdf");
        let f2 = dir.path().join("two.png");
        std::fs::write(&f1, b"%PDF-1.4\n").unwrap();
        std::fs::write(&f2, b"png").unwrap();

        crate::viewport::tab::tests::with_reader(cx, |viewer, window, cx| {
            viewer.document = None;
            viewer.status = crate::viewport::Status::Empty;

            // Open Combine page: hosted in Start shell, NOT a modal Panel.
            viewer.open_combine_page(window, cx);
            assert!(viewer.is_combine_page());
            assert!(viewer.controls.dialog.is_none());
            assert!(viewer.overlay(window, cx).is_some());

            // Add files (simulating drag-and-drop or file picker) and verify render.
            viewer.combine_add_paths(vec![f1, f2], cx);
            assert_eq!(
                viewer.controls.combine_page.as_ref().unwrap().file_names(),
                vec!["one.pdf", "two.png"]
            );
            assert!(viewer.overlay(window, cx).is_some());

            // Alt+Down reorders row 0 -> 1 via keyboard.
            let alt_down = gpui::KeyDownEvent {
                keystroke: gpui::Keystroke::parse("alt-down").unwrap(),
                is_held: false,
                prefer_character_input: false,
            };
            assert!(viewer.combine_key(&alt_down, window, cx));
            assert_eq!(
                viewer.controls.combine_page.as_ref().unwrap().file_names(),
                vec!["two.png", "one.pdf"]
            );

            // Escape keeps the chosen files and closes only an empty page, back to Start Recent.
            let esc = gpui::KeyDownEvent {
                keystroke: gpui::Keystroke::parse("escape").unwrap(),
                is_held: false,
                prefer_character_input: false,
            };
            assert!(viewer.combine_key(&esc, window, cx));
            let page = viewer.controls.combine_page.as_mut().unwrap();
            assert_eq!(page.file_names(), vec!["two.png", "one.pdf"]);
            assert!(page.clear_files());
            assert!(viewer.combine_key(&esc, window, cx));
            assert!(!viewer.is_combine_page());
        });
    }

    #[gpui::test]
    fn closing_asks_before_it_stops_a_running_combine(cx: &mut gpui::TestAppContext) {
        use crate::workspace::close::{Confirmations, Decision, Scope};
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("combine-close", cx);
        let stop = Stop::default();
        let decision = view.update_in(cx, |viewer, window, cx| {
            let mut page = CombinePage::new();
            page.running = Some((stop.clone(), Progress::new(2), 0));
            viewer.controls.combine_page = Some(page);
            viewer.may_close(Scope::Quit, false, &Confirmations::default(), window, cx)
        });
        assert_eq!(decision, Decision::Prompted);
        assert_eq!(
            cx.read(|cx| view.read(cx).dialog_kind()),
            Some("confirm-close")
        );
        assert!(!stop.stopped());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The window is gone when the result comes: it opens nothing and leaves nothing in the store. The version
    /// of a file kept meanwhile is still told when that file is opened next.
    #[gpui::test]
    fn a_result_after_its_window_closed_leaves_a_kept_original_told(cx: &mut gpui::TestAppContext) {
        use crate::store::{
            Store,
            kept_notices::{self, KeptCause, KeptOriginal},
        };
        let root = crate::store::testing::scratch("combine-window-gone");
        let store = Store::open(&root.join("store")).unwrap();
        crate::viewport::tab::tests::install(cx, Some(root.clone()), Some(store.clone()));
        cx.update(crate::field::install);
        let (view, window) = cx.add_window_view(|window, cx| {
            let seed = crate::viewport::TabSeed::default();
            Viewer::tab(
                crate::viewport::tab::tests::test_options(),
                seed,
                window,
                cx,
            )
        });
        let run = Stop::default();
        let reporter = view.update(window, |viewer, cx| {
            let mut page = CombinePage::new();
            page.running = Some((run.clone(), Progress::new(2), 0));
            viewer.controls.combine_page = Some(page);
            let (reporter, events) = combine_progress::reports(cx.background_executor().clone());
            viewer.follow_combine(run, None, events, cx);
            reporter
        });
        let made = root.join("made.pdf");
        std::fs::write(&made, crate::whiteboard::build_blank_pdf(1)).unwrap();
        let name = PathBuf::from("combined.pdf");
        let edits = PilotEdit::generated_in(&store, name.clone(), &made, None).unwrap();
        let documents = store.root().join("documents");
        let stored = || std::fs::read_dir(&documents).unwrap().count();
        assert_eq!(stored(), 1);

        window.update(|window, _| window.remove_window());
        let gone = view.downgrade();
        drop(view);
        cx.run_until_parked();
        assert!(gone.upgrade().is_none());
        let book = root.join("book.pdf");
        let copy = root.join("book (original).pdf");
        std::fs::write(&book, b"%PDF-1.4\n").unwrap();
        std::fs::write(&copy, b"%PDF-1.4 earlier\n").unwrap();
        let kept = KeptOriginal::new(&book, copy.clone(), KeptCause::OtherProgram);
        cx.update(|cx| session::remember_kept_originals(vec![kept.clone()], cx));
        reporter.done(Ok(CombinedOutcome::Opened(Box::new(CombinedResult {
            edits,
            name,
            pages: 1,
            losses: Vec::new(),
        }))));
        cx.run_until_parked();

        assert_eq!(cx.read(|cx| cx.windows().len()), 0);
        assert_eq!(stored(), 0);
        assert_eq!(std::fs::read(&copy).unwrap(), b"%PDF-1.4 earlier\n");
        assert_eq!(kept_notices::find(&root, &book), [kept]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[gpui::test]
    fn combine_uses_effective_pane_width_in_narrow_split_pane(cx: &mut gpui::TestAppContext) {
        struct PaneHost {
            width: gpui::Pixels,
            viewer: gpui::Entity<Viewer>,
        }
        impl gpui::Render for PaneHost {
            fn render(
                &mut self,
                window: &mut gpui::Window,
                cx: &mut gpui::Context<Self>,
            ) -> impl gpui::IntoElement {
                let pane = gpui::size(self.width, window.viewport_size().height);
                self.viewer.update(cx, |viewer, _| viewer.set_pane(pane));
                div()
                    .w_full()
                    .h_full()
                    .flex()
                    .child(div().w(self.width).h_full().child(self.viewer.clone()))
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let f1 = dir.path().join("one.pdf");
        let f2 = dir.path().join("two.png");
        std::fs::write(&f1, b"%PDF-1.4\n").unwrap();
        std::fs::write(&f2, b"png").unwrap();

        crate::viewport::tab::tests::install(cx, None, None);
        cx.update(crate::field::install);
        let (host, cx) = cx.add_window_view(|window, cx| {
            let viewer = cx.new(|cx| {
                Viewer::tab(
                    crate::viewport::tab::tests::test_options(),
                    crate::viewport::TabSeed::default(),
                    window,
                    cx,
                )
            });
            viewer.update(cx, |v, cx| {
                v.open_combine_page(window, cx);
                v.combine_add_paths(vec![f1, f2], cx);
            });
            PaneHost {
                width: px(500.),
                viewer,
            }
        });

        cx.simulate_resize(gpui::size(px(1400.), px(820.)));
        cx.refresh().unwrap();
        cx.run_until_parked();

        let title = cx
            .debug_bounds("combine-list-title")
            .expect("combine-list-title bounds");
        let clear = cx
            .debug_bounds("combine-clear")
            .expect("combine-clear bounds");
        let dropzone = cx
            .debug_bounds("combine-dropzone")
            .expect("combine-dropzone bounds");
        let workbench = cx
            .debug_bounds("combine-workbench")
            .expect("combine-workbench bounds");
        let row0 = cx
            .debug_bounds("combine-row-0")
            .expect("narrow split pane must keep queued file rows visible");
        assert!(
            row0.size.height >= px(48.),
            "narrow split pane must not collapse queued rows to 0 px; row0={row0:?}"
        );
        assert!(
            clear.top() >= title.bottom(),
            "narrow split pane must stack Clear below Output Order heading; title={title:?} clear={clear:?}"
        );
        assert!(
            workbench.top() >= dropzone.bottom() - px(1.),
            "narrow split pane must stack workbench below compact dropzone bar; dropzone={dropzone:?} workbench={workbench:?}"
        );

        // Widen the pane to 1400 px: header actions move back beside the heading.
        cx.update(|_, cx| {
            host.update(cx, |h, cx| {
                h.width = px(1400.);
                cx.notify();
            });
        });
        cx.refresh().unwrap();
        cx.run_until_parked();

        let title_wide = cx
            .debug_bounds("combine-list-title")
            .expect("wide combine-list-title bounds");
        let clear_wide = cx
            .debug_bounds("combine-clear")
            .expect("wide combine-clear bounds");
        assert!(
            clear_wide.left() > title_wide.right(),
            "wide pane must place Clear beside Output Order heading; title={title_wide:?} clear={clear_wide:?}"
        );
        assert_eq!(
            cx.read(|cx| host.read(cx).viewer.read(cx).title(cx)),
            cx.read(|cx| cx
                .global::<Settings>()
                .active
                .strings
                .text("dialogs.combineFiles")
                .to_owned()),
            "Combine tab title must match Stable ('Combine Files')"
        );
    }

    #[gpui::test]
    fn combine_drag_released_outside_list_cancels_without_reordering_next_click(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("combine-drag-out", cx);
        let f1 = dir.join("a.pdf");
        let f2 = dir.join("b.pdf");
        let f3 = dir.join("c.pdf");
        std::fs::write(&f1, b"%PDF-1.4\n").unwrap();
        std::fs::write(&f2, b"%PDF-1.4\n").unwrap();
        std::fs::write(&f3, b"%PDF-1.4\n").unwrap();

        cx.simulate_resize(gpui::size(px(1200.), px(820.)));
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.document = None;
                viewer.status = crate::viewport::Status::Empty;
                viewer.open_combine_page(window, cx);
                viewer.combine_add_paths(vec![f1, f2, f3], cx);
            });
        });
        cx.run_until_parked();

        let drag0 = cx
            .debug_bounds("combine-drag-0")
            .expect("combine-drag-0 bounds")
            .center();
        let row2 = cx
            .debug_bounds("combine-row-2")
            .expect("combine-row-2 bounds")
            .center();
        let outside = cx
            .debug_bounds("combine-dropzone")
            .expect("combine-dropzone bounds")
            .center();

        // Start dragging row 0, drag over row 2, then release outside the workbench.
        let first = cx.debug_bounds("combine-row-0").unwrap();
        let second = cx.debug_bounds("combine-row-1").unwrap();
        assert_eq!(second.top() - first.top(), px(55.));
        assert_eq!(
            cx.debug_bounds("combine-drag-0").unwrap().left() - first.left(),
            px(15.)
        );
        let resting = ["combine-drag-0", "combine-drag-2"].map(|id| cx.debug_bounds(id).unwrap());
        cx.simulate_mouse_down(drag0, MouseButton::Left, gpui::Modifiers::none());
        cx.simulate_mouse_move(row2, MouseButton::Left, gpui::Modifiers::none());
        cx.run_until_parked();
        let marked = ["combine-drag-0", "combine-drag-2"].map(|id| cx.debug_bounds(id).unwrap());
        for (before, after) in resting.iter().zip(&marked) {
            assert!(
                (before.left() - after.left()).abs() <= px(0.5)
                    && (before.top() - after.top()).abs() <= px(0.5),
                "dragging moved a row's content: {before:?} {after:?}"
            );
        }
        cx.simulate_mouse_move(outside, MouseButton::Left, gpui::Modifiers::none());
        cx.simulate_mouse_up(outside, MouseButton::Left, gpui::Modifiers::none());
        cx.run_until_parked();

        cx.update(|_, cx| {
            let page = view.read(cx).controls.combine_page.as_ref().unwrap();
            assert_eq!(
                page.drag_from, None,
                "mouse-up outside workbench must end drag"
            );
            assert_eq!(page.file_names(), vec!["a.pdf", "b.pdf", "c.pdf"]);
        });

        // A plain click on row 2 afterwards must select row 2, not move row 0.
        cx.simulate_mouse_move(row2, None, gpui::Modifiers::none());
        cx.simulate_mouse_down(row2, MouseButton::Left, gpui::Modifiers::none());
        cx.simulate_mouse_up(row2, MouseButton::Left, gpui::Modifiers::none());
        cx.run_until_parked();

        cx.update(|_, cx| {
            let page = view.read(cx).controls.combine_page.as_ref().unwrap();
            assert_eq!(page.file_names(), vec!["a.pdf", "b.pdf", "c.pdf"]);
            assert_eq!(page.selected, Some(2));
        });

        // Nor after a drag that the window's deactivation ended.
        cx.update(|window, _| window.activate_window());
        cx.simulate_mouse_down(drag0, MouseButton::Left, gpui::Modifiers::none());
        cx.simulate_mouse_move(row2, MouseButton::Left, gpui::Modifiers::none());
        cx.deactivate_window();
        cx.update(|window, _| window.activate_window());
        cx.simulate_click(row2, gpui::Modifiers::none());
        cx.run_until_parked();
        cx.update(|_, cx| {
            let page = view.read(cx).controls.combine_page.as_ref().unwrap();
            assert_eq!(page.file_names(), vec!["a.pdf", "b.pdf", "c.pdf"]);
        });

        // Normal drag-and-drop inside the list still reorders row 0 -> 2.
        cx.simulate_mouse_down(drag0, MouseButton::Left, gpui::Modifiers::none());
        cx.simulate_mouse_move(row2, MouseButton::Left, gpui::Modifiers::none());
        cx.simulate_mouse_up(row2, MouseButton::Left, gpui::Modifiers::none());
        cx.run_until_parked();

        cx.update(|_, cx| {
            let page = view.read(cx).controls.combine_page.as_ref().unwrap();
            assert_eq!(page.drag_from, None);
            assert_eq!(page.file_names(), vec!["b.pdf", "c.pdf", "a.pdf"]);
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn combine_narrow_window_stacks_the_rail_and_scrolls_to_the_footer(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("combine-narrow", cx);
        let files: Vec<PathBuf> = ["a.pdf", "b.pdf", "c.pdf"].map(|f| dir.join(f)).into();
        for file in &files {
            std::fs::write(file, b"%PDF-1.4\n").unwrap();
        }
        cx.simulate_resize(gpui::size(px(420.), px(600.)));
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.document = None;
                viewer.status = crate::viewport::Status::Empty;
                viewer.open_combine_page(window, cx);
                viewer.combine_add_paths(files, cx);
            });
        });
        cx.run_until_parked();

        let rail = cx.debug_bounds("start-rail").unwrap();
        assert!(rail.size.height > px(3. * 38.), "stacked rail: {rail:?}");
        let name_row = cx.debug_bounds("combine-row-0").unwrap();
        assert!(
            name_row.size.height > px(70.),
            "wrapped actions: {name_row:?}"
        );
        let submit = cx.debug_bounds("combine-submit").unwrap();
        assert!(
            submit.bottom() > px(600.),
            "starts below the fold: {submit:?}"
        );

        cx.simulate_event(gpui::ScrollEvent {
            position: rail.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-5000.))),
            ..Default::default()
        });
        cx.run_until_parked();
        let submit = cx.debug_bounds("combine-submit").unwrap();
        assert!(
            submit.bottom() <= px(600.),
            "scrolled into view: {submit:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn combine_stacked_queue_keeps_the_footer_visible(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("combine-stacked", cx);
        let files: Vec<_> = (0..20).map(|i| dir.join(format!("{i}.pdf"))).collect();
        for file in &files {
            std::fs::write(file, b"%PDF-1.4\n").unwrap();
        }
        cx.simulate_resize(gpui::size(px(900.), px(800.)));
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.document = None;
                viewer.status = crate::viewport::Status::Empty;
                viewer.open_combine_page(window, cx);
                viewer.combine_add_paths(files[..3].to_vec(), cx);
            });
        });
        cx.run_until_parked();

        let footer = cx.debug_bounds("combine-submit").unwrap();
        assert!(
            footer.bottom() > px(670.) && footer.bottom() < px(800.),
            "{footer:?}"
        );

        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.combine_add_paths(files[3..].to_vec(), cx)
            });
        });
        cx.run_until_parked();
        assert_eq!(
            cx.debug_bounds("combine-submit").unwrap().bottom(),
            footer.bottom()
        );

        cx.simulate_resize(gpui::size(px(960.), px(600.)));
        cx.run_until_parked();
        let list = cx.debug_bounds("combine-file-list").unwrap();
        let submit = cx.debug_bounds("combine-submit").unwrap();
        for (index, name) in ["combine-row-0", "combine-row-1", "combine-row-2"]
            .into_iter()
            .enumerate()
        {
            let row = cx.debug_bounds(name).unwrap();
            assert!(
                row.top() >= list.top() - px(1.) && row.bottom() <= list.bottom() + px(1.),
                "row {index} must fit in {list:?}, row={row:?}"
            );
        }
        assert!(submit.bottom() <= px(600.), "{submit:?}");
        assert!(list.bottom() < submit.top(), "{list:?} {submit:?}");

        cx.simulate_resize(gpui::size(px(900.), px(500.)));
        cx.run_until_parked();
        let list = cx.debug_bounds("combine-file-list").unwrap();
        let row = cx.debug_bounds("combine-row-1").unwrap();
        assert!(row.bottom() <= list.bottom() + px(1.), "{row:?} {list:?}");
        let footer = cx.debug_bounds("combine-submit").unwrap();
        let shell = cx.debug_bounds("combine-page-shell").unwrap();
        if footer.bottom() > shell.bottom() {
            let rail = cx.debug_bounds("start-rail").unwrap();
            cx.simulate_event(gpui::ScrollEvent {
                position: rail.center(),
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-5000.))),
                ..Default::default()
            });
            cx.run_until_parked();
        }
        let footer = cx.debug_bounds("combine-submit").unwrap();
        assert!(footer.top() >= shell.top() && footer.bottom() <= shell.bottom() + px(1.));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn combine_low_windows_keep_two_rows_and_scroll_the_whole_page(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("combine-low", cx);
        let files: Vec<_> = (0..30).map(|i| dir.join(format!("{i}.pdf"))).collect();
        for file in &files {
            std::fs::write(file, b"%PDF-1.4\n").unwrap();
        }
        cx.simulate_scale_factor_change(2.0);
        for (width, height, count) in [
            (760., 458., 1),
            (760., 458., 30),
            (640., 400., 2),
            (480., 300., 30),
            (480., 320., 2),
            (1400., 300., 30),
        ] {
            cx.simulate_resize(gpui::size(px(width), px(height)));
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.document = None;
                    viewer.status = crate::viewport::Status::Empty;
                    viewer.open_combine_page(window, cx);
                    let page = viewer.controls.combine_page.as_mut().unwrap();
                    assert!(page.clear_files());
                    page.scroll.set_offset(gpui::point(px(0.), px(0.)));
                    viewer.combine_add_paths(files[..count].to_vec(), cx);
                });
            });
            cx.refresh().unwrap();
            cx.run_until_parked();
            let shell = cx.debug_bounds("combine-page-shell").unwrap();
            let wheel = |cx: &mut gpui::VisualTestContext, position, delta| {
                cx.simulate_event(gpui::ScrollEvent {
                    position,
                    delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), delta)),
                    ..Default::default()
                });
                cx.run_until_parked();
            };
            // Outer wheel in the shell padding, outside the nested file list,
            // including when the centered side rail has already scrolled.
            let rail = cx.debug_bounds("start-rail").unwrap();
            let outer = gpui::point(rail.left() - px(2.), shell.center().y);
            wheel(cx, outer, px(5000.));
            wheel(cx, outer, px(5000.));
            let list = cx.debug_bounds("combine-file-list").unwrap();
            let first = cx.debug_bounds("combine-row-0").unwrap();
            let last_selector = if count == 1 {
                "combine-row-0"
            } else {
                "combine-row-1"
            };
            let last = cx.debug_bounds(last_selector).unwrap();
            assert!(
                first.top() >= list.top() - px(1.) && last.bottom() <= list.bottom() + px(1.),
                "{width}x{height}, {count} files: {first:?} {last:?} in {list:?}"
            );
            if last.bottom() > shell.bottom() {
                wheel(cx, outer, shell.top() - list.top());
            }
            let first = cx.debug_bounds("combine-row-0").unwrap();
            let last = cx.debug_bounds(last_selector).unwrap();
            assert!(
                first.top() >= shell.top() - px(1.) && last.bottom() <= shell.bottom() + px(1.),
                "{width}x{height}, {count} files: rows outside {shell:?}: {first:?} {last:?}"
            );
            if count == 30 {
                let last = cx.debug_bounds("combine-row-29").unwrap();
                wheel(cx, first.center(), px(-5000.));
                assert!(cx.debug_bounds("combine-row-29").unwrap().top() < last.top());
            }
            wheel(cx, outer, px(-5000.));
            wheel(cx, outer, px(-5000.));
            let submit = cx.debug_bounds("combine-submit").unwrap();
            assert!(
                submit.top() >= shell.top() - px(1.) && submit.bottom() <= shell.bottom() + px(1.),
                "{width}x{height}, {count} files: submit outside {shell:?}: {submit:?}"
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn combine_low_window_wheel_scrolls_list_before_page(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("combine-wheel", cx);
        let files: Vec<_> = (0..30).map(|i| dir.join(format!("{i}.pdf"))).collect();
        for file in &files {
            std::fs::write(file, b"%PDF-1.4\n").unwrap();
        }
        cx.simulate_scale_factor_change(2.0);
        cx.simulate_resize(gpui::size(px(480.), px(320.)));
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.document = None;
                viewer.status = crate::viewport::Status::Empty;
                viewer.open_combine_page(window, cx);
                viewer.combine_add_paths(files, cx);
            });
        });
        cx.refresh().unwrap();
        cx.run_until_parked();
        let handle = cx.update(|_, cx| {
            view.read(cx)
                .controls
                .combine_page
                .as_ref()
                .unwrap()
                .scroll
                .clone()
        });
        let shell = cx.debug_bounds("combine-page-shell").unwrap();
        let rail = cx.debug_bounds("start-rail").unwrap();
        let outer = gpui::point(rail.left() - px(2.), shell.center().y);
        let wheel = |cx: &mut gpui::VisualTestContext, position, lines| {
            cx.simulate_event(gpui::ScrollEvent {
                position,
                delta: gpui::ScrollDelta::Lines(gpui::point(0., lines)),
                ..Default::default()
            });
            cx.run_until_parked();
        };
        // Bring the actual list into view without moving it inside its scrollport.
        for _ in 0..100 {
            let top = cx.debug_bounds("combine-file-list").unwrap().top();
            if top <= shell.center().y {
                break;
            }
            wheel(cx, outer, -1.);
            assert!(cx.debug_bounds("combine-file-list").unwrap().top() < top);
        }
        let list = cx.debug_bounds("combine-file-list").unwrap();
        let visible_top = list.top().max(shell.top());
        let visible_bottom = list.bottom().min(shell.bottom());
        assert!(visible_bottom > visible_top);
        assert!(
            cx.debug_bounds("combine-submit").unwrap().bottom() > shell.bottom(),
            "outer page must still have room"
        );
        assert_eq!(handle.offset().y, px(0.));
        assert!(handle.max_offset().y > px(0.));
        let inside = gpui::point(list.center().x, (visible_top + visible_bottom) / 2.);
        let first = cx.debug_bounds("combine-row-0").unwrap();
        wheel(cx, inside, -1.);
        assert!(handle.offset().y < px(0.), "first wheel must move the list");
        assert_eq!(
            cx.debug_bounds("combine-file-list").unwrap().top(),
            list.top(),
            "outer page must not move"
        );
        assert!(cx.debug_bounds("combine-row-0").unwrap().top() < first.top());
        wheel(cx, inside, -10000.);
        assert_eq!(handle.offset().y, -handle.max_offset().y);
        assert_eq!(
            cx.debug_bounds("combine-file-list").unwrap().top(),
            list.top()
        );
        wheel(cx, inside, -1.);
        assert_eq!(handle.offset().y, -handle.max_offset().y);
        assert!(
            cx.debug_bounds("combine-file-list").unwrap().top() < list.top(),
            "at the list end the outer page must scroll"
        );

        let list = cx.debug_bounds("combine-file-list").unwrap();
        let inside = gpui::point(
            list.center().x,
            (list.top().max(shell.top()) + list.bottom().min(shell.bottom())) / 2.,
        );
        wheel(cx, inside, 1.);
        assert!(handle.offset().y > -handle.max_offset().y);
        assert_eq!(
            cx.debug_bounds("combine-file-list").unwrap().top(),
            list.top()
        );
        wheel(cx, inside, 10000.);
        assert_eq!(handle.offset().y, px(0.));
        assert_eq!(
            cx.debug_bounds("combine-file-list").unwrap().top(),
            list.top()
        );
        wheel(cx, inside, 1.);
        assert_eq!(handle.offset().y, px(0.));
        assert!(cx.debug_bounds("combine-file-list").unwrap().top() > list.top());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn combined_input_error_names_failed_frame_and_keeps_queue(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("combine-frame-failure", cx);
        let paths = [dir.join("first.pdf"), dir.join("broken.tif")];
        for path in &paths {
            std::fs::write(path, b"generated").unwrap();
        }
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.document = None;
                viewer.status = crate::viewport::Status::Empty;
                viewer.open_combine_page(window, cx);
                viewer.combine_add_paths(paths.to_vec(), cx);
                viewer.run_combine_for_test(Stop::default());
                let marker = format!(
                    "EVB_COMBINE_INPUT\n{}",
                    json!({"input":1,"name":"broken.tif","page":7,"detail":"bad strip"})
                );
                viewer.combine_event(
                    Ran::Done(Err(Some(Error::new("native-failure", marker)))),
                    cx,
                );
                let page = viewer.controls.combine_page.as_ref().unwrap();
                assert!(page.running.is_none());
                assert_eq!(page.file_names(), vec!["first.pdf", "broken.tif"]);
                let label = text(cx, "searchResults.page").replace(
                    "{page}",
                    &cx.global::<Settings>().active.strings.format_uint(7),
                );
                assert_eq!(
                    page.notice.as_ref().unwrap().message,
                    format!(
                        "{} \u{2068}broken.tif\u{2069} ({label})",
                        text(cx, "combinePdf.combineFailed")
                    )
                );
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn combine_picker_reports_errors_and_keeps_cancel_silent(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("combine-picker", cx);
        let input = dir.join("pick.pdf");
        std::fs::write(&input, b"%PDF-1.4\n").unwrap();

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let expected_err = text(cx, "errors.file.open");
                viewer.document = None;
                viewer.status = crate::viewport::Status::Empty;
                viewer.open_combine_page(window, cx);

                // Explicit cancel stays silent and leaves the queue untouched.
                viewer.controls.set_picker(true);
                viewer.finish_combine_pick::<&str>(Ok(Ok(None)), cx);
                let page = viewer.controls.combine_page.as_ref().unwrap();
                assert!(page.files.is_empty());
                assert!(page.notice.is_none());

                // Portal error shows the existing file-open error.
                viewer.controls.set_picker(true);
                viewer.finish_combine_pick(Ok(Err("portal unavailable")), cx);
                let page = viewer.controls.combine_page.as_ref().unwrap();
                assert!(page.files.is_empty());
                let notice = page.notice.as_ref().expect("portal error must set notice");
                assert_eq!(notice.message, expected_err);
                assert!(notice.error_id.is_some());

                // Dropped sender shows the same error.
                viewer.controls.combine_page.as_mut().unwrap().notice = None;
                viewer.controls.set_picker(true);
                viewer.finish_combine_pick::<&str>(Err(futures::channel::oneshot::Canceled), cx);
                let page = viewer.controls.combine_page.as_ref().unwrap();
                let notice = page
                    .notice
                    .as_ref()
                    .expect("dropped sender must set notice");
                assert_eq!(notice.message, expected_err);
                assert!(notice.error_id.is_some());

                // Chosen files are added normally.
                viewer.controls.set_picker(true);
                viewer.finish_combine_pick::<&str>(Ok(Ok(Some(vec![input.clone()]))), cx);
                let page = viewer.controls.combine_page.as_ref().unwrap();
                assert_eq!(page.file_names(), vec!["pick.pdf"]);

                // A late failure after the panel closed does not reopen or surface it.
                viewer.controls.combine_page = None;
                viewer.controls.set_picker(true);
                viewer.finish_combine_pick(Ok(Err("late portal failure")), cx);
                assert!(viewer.controls.combine_page.is_none());
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn one_long_file_shows_its_pages_and_cancel_keeps_the_queue(cx: &mut gpui::TestAppContext) {
        use crate::engine;
        use std::time::Instant;
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("combine-progress", cx);
        let input = dir.join("scan.tif");
        std::fs::write(&input, b"II*\0").unwrap();
        let stop = Stop::default();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.document = None;
                viewer.status = crate::viewport::Status::Empty;
                viewer.open_combine_page(window, cx);
                viewer.combine_add_paths(vec![input.clone()], cx);
                let page = viewer.controls.combine_page.as_mut().unwrap();
                page.running = Some((stop.clone(), Progress::new(1), 0));
                cx.notify();
            });
        });
        cx.run_until_parked();
        let fill = |cx: &mut gpui::VisualTestContext| {
            let fill = cx.debug_bounds("combine-progress-bar-fill")?;
            let bar = cx.debug_bounds("combine-progress-bar")?;
            Some(fill.size.width / bar.size.width)
        };
        assert_eq!(fill(cx), None, "a sweep until the pages are known");
        let height = |id: &'static str, cx: &mut gpui::VisualTestContext| {
            cx.debug_bounds(id).unwrap().size.height
        };
        assert_eq!(
            height("combine-cancel", cx),
            height("combine-submit", cx),
            "Cancel does not move the footer"
        );

        let mut counter = combine_progress::Counter::new(1);
        let mut event = engine::Progress {
            completed: 0,
            total: 1,
            phase: Some("reading-pages".into()),
            page: None,
            input: Some(0),
            pages: Some(2280),
        };
        counter.engine(&event, Instant::now());
        for (page, line) in [(412, "Page 412 of 2,280"), (1800, "Page 1,800 of 2,280")] {
            event.phase = Some("pages".into());
            event.pages = None;
            event.page = Some(page);
            let at = counter.engine(&event, Instant::now());
            cx.update(|_, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.combine_event(Ran::Progress(at), cx);
                    let page = viewer.controls.combine_page.as_ref().unwrap();
                    let strings = &cx.global::<Settings>().active.strings;
                    assert_eq!(page.running.as_ref().unwrap().1.line(strings), line);
                    cx.notify();
                });
            });
            cx.run_until_parked();
            // The bar glides, one drawn frame after the other.
            for _ in 0..60 {
                cx.executor()
                    .advance_clock(std::time::Duration::from_millis(16));
                cx.update(|window, cx| window.simulate_next_frame(cx));
                cx.run_until_parked();
            }
            let filled = fill(cx).expect("a counted bar");
            let share = page as f32 / 2280.;
            assert!((filled - share).abs() < 0.01, "{filled} for {share}");
        }

        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                assert!(viewer.combining(&stop));
                viewer.combine_cancel(cx);
                assert!(stop.stopped() && !viewer.combining(&stop));
                let page = viewer.controls.combine_page.as_ref().unwrap();
                assert!(!page.is_busy());
                assert_eq!(page.file_names(), vec!["scan.tif"]);
                assert!(page.notice.is_none());
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn every_combine_page_key_exists_in_all_nine_locales() {
        for (index, (code, _)) in crate::shell::catalog::LANGUAGES.iter().enumerate() {
            let strings = Strings::new(index);
            for key in [
                "combinePdf.title",
                "combinePdf.pageEyebrow",
                "combinePdf.dropTitle",
                "combinePdf.dropDescription",
                "combinePdf.chooseFiles",
                "combinePdf.addMore",
                "combinePdf.listTitle",
                "combinePdf.clear",
                "combinePdf.combining",
                "combinePdf.combineFailed",
                "combinePdf.remove",
                "combinePdf.passwordProtected",
                "combinePdf.tryAgain",
                "combinePdf.removeFile",
                "combinePdf.moveUp",
                "combinePdf.moveDown",
                "combinePdf.dragToReorder",
                "combinePdf.reorderAnnouncement",
                "combinePdf.progressTitle",
                "combinePdf.progressReading",
                "combinePdf.progressPage",
                "combinePdf.progressFile",
                "combinePdf.progressWriting",
                "combinePdf.outputHint",
                "combinePdf.discardPending",
                "combinePdf.keptTitle",
                "errors.disk.finishedPdf",
                "errors.disk.finishedPdfWrite",
                "combinePdf.keptClosingTitle",
                "combinePdf.keptClosingDescription",
                "combinePdf.unverifiedCopy",
                "combinePdf.recoveredCopy",
                "combinePdf.leaveWhileRunning",
                "combinePdf.matchImagePageWidths",
                "combinePdf.matchImagePageWidthsHint",
                "dialogs.combineFiles",
                "toolbar.saveAs",
                "common.back",
                "common.cancel",
                "common.retry",
            ] {
                let value = strings.text(key);
                assert!(value != key && !value.trim().is_empty(), "{code} {key}");
            }
            for count_key in [
                "combinePdf.fileCount",
                "combinePdf.combineCountAction",
                "combinePdf.unsupportedFiles",
                "export.pageCount",
            ] {
                let one = strings.count(count_key, 1);
                let three = strings.count(count_key, 3);
                assert!(one != count_key && !one.contains('{'), "{code} {count_key}");
                assert!(
                    three != count_key && !three.contains('{'),
                    "{code} {count_key}"
                );
            }
        }
    }

    #[test]
    fn combine_probe_error_mapping_and_moved_page_keep_clear_reasons() {
        let strings = Strings::default();
        let pdf = Path::new("report.pdf");
        let djvu = Path::new("book.djvu");
        for code in ["encrypted", "needs-password"] {
            assert_eq!(probe_error_key(pdf, code), "combinePdf.passwordProtected");
        }
        assert_eq!(probe_error_key(pdf, "no-pages"), "errors.file.noPages");
        assert_eq!(
            probe_error_key(djvu, "not-djvu-html"),
            "errors.file.notDjvuHtml"
        );
        assert_eq!(
            probe_error_key(Path::new("scan.png"), "invalid"),
            "errors.file.invalid"
        );

        // `moved()` preserves already-probed page counts and failures.
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.pdf");
        let b = dir.path().join("b.pdf");
        std::fs::write(&a, b"%PDF-1.4\n").unwrap();
        std::fs::write(&b, b"%PDF-1.4\n").unwrap();
        let mut page = CombinePage::new();
        page.add_paths(vec![a, b], &strings);
        let page_gen = page.generation;
        let id_a = page.files[0].id;
        let id_b = page.files[1].id;
        assert!(page.apply_probe_outcome(
            page_gen,
            id_a,
            combine::ProbeOutcome {
                size: Some(1024),
                status: combine::ProbeStatus::Pages(312),
            },
        ));
        assert!(page.apply_probe_outcome(
            page_gen,
            id_b,
            combine::ProbeOutcome {
                size: Some(512),
                status: combine::ProbeStatus::Invalid(Error::new("corrupt-xref", "bad xref")),
            },
        ));
        let moved = page.moved();
        assert_ne!(
            moved.generation, page_gen,
            "moved page gets a fresh generation"
        );
        assert_eq!(moved.files[0].size, Some(1024));
        assert_eq!(moved.files[0].probe, ProbeState::Ready(312));
        assert_eq!(
            moved.files[1].probe,
            ProbeState::Failed("errors.file.invalid")
        );
    }

    #[gpui::test]
    fn combine_shows_page_counts_summary_and_blocks_until_damaged_file_is_removed(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("combine-probe-ui", cx);
        let good_a = dir.join("book.pdf");
        let broken = dir.join("locked.pdf");
        let good_b = dir.join("appendix.pdf");
        std::fs::write(&good_a, vec![b'a'; 2048]).unwrap();
        std::fs::write(&broken, vec![b'b'; 1024]).unwrap();
        std::fs::write(&good_b, vec![b'c'; 4096]).unwrap();

        let (page_gen, id_a, id_bad, id_b) = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.document = None;
                viewer.status = crate::viewport::Status::Empty;
                viewer.open_combine_page(window, cx);
                viewer.combine_add_paths(vec![good_a.clone(), broken.clone(), good_b.clone()], cx);
                let page = viewer.controls.combine_page.as_mut().unwrap();
                page.stop_probes();
                let strings = &cx.global::<Settings>().active.strings;
                // While reading: foot shows file count alone (no partial page sum).
                assert_eq!(page.list_summary(strings), "3 files");
                assert!(!page.has_failed_files());
                let ids = (
                    page.generation,
                    page.files[0].id,
                    page.files[1].id,
                    page.files[2].id,
                );
                cx.notify();
                ids
            })
        });
        cx.run_until_parked();
        let list = cx.debug_bounds("combine-file-list").unwrap();
        let summary = cx.debug_bounds("combine-list-summary").unwrap();
        assert!(
            summary.top() >= list.bottom() - px(1.),
            "summary must sit at the foot of the list: list={list:?} summary={summary:?}"
        );
        assert!(cx.debug_bounds("combine-row-error-1").is_none());

        // Probe results land: two valid files and one password-protected file.
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let strings = cx.global::<Settings>().active.strings.clone();
                let page = viewer.controls.combine_page.as_mut().unwrap();
                assert!(page.apply_probe_outcome(
                    page_gen,
                    id_a,
                    combine::ProbeOutcome {
                        size: Some(2048),
                        status: combine::ProbeStatus::Pages(312),
                    },
                ));
                assert!(page.apply_probe_outcome(
                    page_gen,
                    id_bad,
                    combine::ProbeOutcome {
                        size: Some(1024),
                        status: combine::ProbeStatus::Invalid(Error::new(
                            "encrypted",
                            "needs password",
                        )),
                    },
                ));
                assert!(page.apply_probe_outcome(
                    page_gen,
                    id_b,
                    combine::ProbeOutcome {
                        size: Some(4096),
                        status: combine::ProbeStatus::Pages(892),
                    },
                ));
                assert!(page.has_failed_files());
                assert_eq!(page.list_summary(&strings), "3 files");
                cx.notify();
            });
        });
        cx.run_until_parked();

        // Damaged row displays its error reason and Remove button; Combine stays blocked.
        assert!(cx.debug_bounds("combine-row-error-1").is_some());
        let remove_bad = cx.debug_bounds("combine-remove-1").unwrap();
        let submit = cx.debug_bounds("combine-submit").unwrap();
        cx.simulate_click(submit.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                assert!(
                    !viewer.combine_running(),
                    "disabled Combine click must not start"
                );
                viewer.combine_run(cx);
                assert!(
                    !viewer.combine_running(),
                    "combine_run must refuse failed files"
                );
            });
        });

        // Clicking Remove removes the damaged file, shows total pages, and re-enables Combine.
        cx.simulate_click(remove_bad.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("combine-row-error-1").is_none());
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let strings = cx.global::<Settings>().active.strings.clone();
                let page = viewer.controls.combine_page.as_mut().unwrap();
                assert_eq!(page.file_names(), vec!["book.pdf", "appendix.pdf"]);
                assert!(!page.has_failed_files());
                assert_eq!(page.list_summary(&strings), "2 files · 1,204 pages");
                // A late probe result for the removed file is ignored.
                assert!(!page.apply_probe_outcome(
                    page_gen,
                    id_bad,
                    combine::ProbeOutcome {
                        size: Some(1024),
                        status: combine::ProbeStatus::Invalid(Error::new("invalid", "stale")),
                    },
                ));
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn stale_probe_result_from_closed_page_cannot_disable_reopened_page(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("combine-stale-gen", cx);
        let old_file = dir.join("old-damaged.pdf");
        let new_file = dir.join("fresh-good.pdf");
        std::fs::write(&old_file, b"broken").unwrap();
        std::fs::write(&new_file, b"%PDF-1.7\n").unwrap();

        let (old_gen, old_row_id) = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.document = None;
                viewer.status = crate::viewport::Status::Empty;
                viewer.open_combine_page(window, cx);
                viewer.combine_add_paths(vec![old_file.clone()], cx);
                let page = viewer.controls.combine_page.as_ref().unwrap();
                let ids = (page.generation, page.files[0].id);
                // Close the first page while its row 1 probe is in flight.
                viewer.close_combine_page(window, cx);
                // Reopen Combine in the same viewer and add a completely different file.
                viewer.open_combine_page(window, cx);
                viewer.combine_add_paths(vec![new_file.clone()], cx);
                ids
            })
        });
        cx.run_until_parked();

        cx.update(|_, cx| {
            view.update(cx, |viewer, _| {
                let page = viewer.controls.combine_page.as_mut().unwrap();
                // Both pages started row IDs at 1, but generations differ.
                assert_eq!(page.files[0].id, old_row_id);
                assert_ne!(page.generation, old_gen);

                // A late Invalid result from the closed page must be discarded.
                let stale_delivery = combine::ProbeDelivery {
                    generation: old_gen,
                    row_id: old_row_id,
                    stop: Stop::default(),
                    outcome: combine::ProbeOutcome {
                        size: Some(6),
                        status: combine::ProbeStatus::Invalid(Error::new(
                            "corrupt-xref",
                            "old damaged",
                        )),
                    },
                };
                assert!(!page.apply_probe_delivery(stale_delivery, &Strings::default()));

                // A cancelled delivery for the current generation must also be discarded.
                let cancelled = Stop::default();
                cancelled.stop();
                let cancelled_delivery = combine::ProbeDelivery {
                    generation: page.generation,
                    row_id: page.files[0].id,
                    stop: cancelled,
                    outcome: combine::ProbeOutcome {
                        size: Some(9),
                        status: combine::ProbeStatus::Invalid(Error::new(
                            "corrupt-xref",
                            "cancelled",
                        )),
                    },
                };
                assert!(!page.apply_probe_delivery(cancelled_delivery, &Strings::default()));

                assert!(!page.has_failed_files());
                assert!(matches!(
                    page.files[0].probe,
                    ProbeState::Unknown | ProbeState::Reading
                ));
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn unknown_probe_shows_try_again_and_never_disables_combine(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("combine-unknown-retry", cx);
        let photo = dir.join("scan.png");
        std::fs::write(&photo, b"GIF89a").unwrap();
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([10, 20, 30, 255]));
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.document = None;
                viewer.status = crate::viewport::Status::Empty;
                viewer.open_combine_page(window, cx);
                viewer.combine_add_paths(vec![photo.clone()], cx);
            });
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while cx.debug_bounds("combine-retry-0").is_none() {
            cx.run_until_parked();
            assert!(
                std::time::Instant::now() < deadline,
                "unknown format did not offer retry"
            );
            std::thread::yield_now();
        }
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let strings = cx.global::<Settings>().active.strings.clone();
                let page = viewer.controls.combine_page.as_mut().unwrap();
                assert_eq!(page.files[0].probe, ProbeState::Unknown);
                assert!(
                    !page.has_failed_files(),
                    "Unknown must never disable Combine"
                );
                assert_eq!(page.list_summary(&strings), "1 file");
                cx.notify();
            });
        });
        cx.run_until_parked();

        // Unknown shows no error, keeps Combine clickable, and offers "Try again".
        assert!(cx.debug_bounds("combine-row-error-0").is_none());
        let submit = cx.debug_bounds("combine-submit").unwrap();

        // Clicking Combine with an Unknown row is NOT blocked (reaches combine_run -> no store -> notice).
        cx.simulate_click(submit.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let page = viewer.controls.combine_page.as_mut().unwrap();
                assert!(
                    page.notice.is_some(),
                    "Combine click with Unknown row must proceed into combine_run"
                );
                page.notice = None;
                cx.notify();
            });
        });
        cx.run_until_parked();

        img.save(&photo).unwrap();
        let expected_size = std::fs::metadata(&photo).unwrap().len();

        // Clicking "Try again" re-probes off-thread on the shared lane and populates size + page count.
        let retry_btn = cx.debug_bounds("combine-retry-0").unwrap();
        cx.simulate_click(retry_btn.center(), gpui::Modifiers::none());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let ready = cx.update(|_, cx| {
                view.read(cx)
                    .controls
                    .combine_page
                    .as_ref()
                    .is_some_and(|p| p.files[0].probe == ProbeState::Ready(1))
            });
            if ready {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "Try again did not finish probing scan.png in time"
            );
            std::thread::yield_now();
        }
        cx.update(|_, cx| {
            let viewer = view.read(cx);
            let page = viewer.controls.combine_page.as_ref().unwrap();
            assert_eq!(page.files[0].size, Some(expected_size));
            assert_eq!(page.files[0].probe, ProbeState::Ready(1));
        });
        assert!(cx.debug_bounds("combine-retry-0").is_none());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn indirect_recall_notice_keeps_technical_detail_out_of_the_filename() {
        let strings = crate::shell::catalog::Strings::default();
        let diagnostic = "Provider not running (os error 362)";
        let (line, detail, file) =
            combine_failure_notice(&Error::new("online-only-part", diagnostic), &strings);
        assert_eq!(file, None);
        assert!(detail.as_deref().is_some_and(|d| d.contains(diagnostic)));
        assert!(!line.contains(diagnostic));
        assert_eq!(
            line,
            "Part of this document could not be downloaded. Check your connection and try again."
        );
    }

    #[test]
    fn combine_filenames_are_not_os_diagnostics() {
        let strings = Strings::default();
        let name = if cfg!(windows) {
            "sample (os error 112).pdf"
        } else {
            "sample (os error 28).pdf"
        };
        let (line, _, file) = combine_failure_notice(&Error::new("online-only", name), &strings);
        assert_eq!(file.as_deref(), Some(name));
        assert!(line.contains(strings.text("errors.file.onlineOnly")));
        let marker = format!(
            "EVB_COMBINE_INPUT\n{}",
            json!({"input":0,"name":name,"page":3,"detail":"bad strip"})
        );
        for code in ["native-failure", "online-only"] {
            let (line, detail, file) = combine_failure_notice(&Error::new(code, &marker), &strings);
            assert_eq!(file, Some(strings.file_page(name, Some(3))));
            assert!(detail.is_none());
            assert!(line.contains(name));
            assert!(!line.contains(strings.text("errors.disk.full")));
        }
        let oversized_marker = format!(
            "EVB_COMBINE_INPUT\n{}",
            json!({"input":0,"name":name,"page":null,"detail":format!("Image is too large to combine: {name}")})
        );
        let (line, detail, file) =
            combine_failure_notice(&Error::new("too-large", &oversized_marker), &strings);
        assert_eq!(file, Some(strings.file_page(name, None)));
        assert!(detail.is_none());
        assert!(line.contains(name));
        assert!(!line.contains(strings.text("errors.disk.full")));
    }

    #[test]
    fn combine_failure_notice_surfaces_disk_full_and_online_only() {
        let strings = crate::shell::catalog::Strings::default();
        let (line, detail, file) = combine_failure_notice(
            &Error::new("temporary-disk-full", "write failed (os error 28)").with_reason(
                crate::engine::UserReason::TemporaryDiskFull(PathBuf::from("/tmp")),
            ),
            &strings,
        );
        assert_eq!(line, strings.text("errors.disk.temporaryFull"));
        assert!(detail.is_some());
        assert!(file.is_none());

        let (app_line, app_detail, app_file) = combine_failure_notice(
            &Error::new("app-disk-full", "store full").with_reason(
                crate::engine::UserReason::AppDiskFull(PathBuf::from("/data")),
            ),
            &strings,
        );
        assert_eq!(app_line, strings.text("errors.disk.appFull"));
        assert!(app_detail.is_some());
        assert!(app_file.is_none());

        let (cloud_line, cloud_detail, cloud_file) =
            combine_failure_notice(&Error::new("online-only", "report.pdf"), &strings);
        assert_eq!(cloud_file.as_deref(), Some("report.pdf"));
        assert!(cloud_line.contains("report.pdf"));
        assert!(cloud_line.contains(strings.text("errors.file.onlineOnly")));
        assert!(cloud_detail.is_some());

        let (neutral_line, neutral_detail, neutral_file) = combine_failure_notice(
            &Error::new("disk-full", "write failed (os error 28)"),
            &strings,
        );
        assert_eq!(neutral_line, strings.text("errors.disk.full"));
        assert!(neutral_detail.is_some());
        assert!(neutral_file.is_none());
    }

    fn make_kept_for_test(
        scratch_root: &Path,
        name: PathBuf,
        folder: PathBuf,
        inputs: Vec<PathBuf>,
        bytes: &[u8],
    ) -> KeptCombined {
        let output = crate::jobs::Output::for_test(scratch_root);
        std::fs::write(&output.path, bytes).unwrap();
        let combined = combine::Combined {
            output,
            pages: 1,
            losses: Vec::new(),
        };
        KeptCombined {
            adoption: crate::store::fsio::random_uuid(),
            combined: Arc::new(combined),
            name,
            folder,
            size_bytes: Some(bytes.len() as u64),
            inputs,
            run: Stop::default().run(),
        }
    }

    #[gpui::test]
    fn combine_exit_retires_only_its_proven_adoption(cx: &mut gpui::TestAppContext) {
        use std::fs;
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("combine-exit", cx);
        let store = crate::store::Store::open(&dir.join("store")).unwrap();
        let bytes = crate::whiteboard::build_blank_pdf(1);
        let copy = dir.join("elsewhere.pdf");
        for exit in ["cancel", "discard", "close", "unknown", "save"] {
            let held = make_kept_for_test(
                &dir.join("scratch"),
                dir.join("Made.pdf"),
                store.root().to_owned(),
                vec![],
                &bytes,
            );
            let scratch = held.combined.output.path.clone();
            let folder = store.root().join("documents").join(&held.adoption);
            drop(
                PilotEdit::generated_in(
                    &store,
                    held.name.clone(),
                    &scratch,
                    Some(held.adoption.clone()),
                )
                .unwrap(),
            );
            let release = crate::store::drill::testing::hold_comparison();
            if exit == "unknown" {
                fs::write(folder.join("r1.pdf"), b"different work").unwrap();
            }
            view.update_in(cx, |v, w, cx| {
                cx.global_mut::<session::Session>().store = Some(store.clone());
                v.document = None;
                v.status = crate::viewport::Status::Empty;
                v.open_combine_page(w, cx);
                if exit == "cancel" {
                    let stop = Stop::default();
                    v.run_combine_for_test(stop.clone());
                    v.combine_cancel(cx);
                    v.follow_combine(
                        stop,
                        None,
                        futures::stream::iter([Ran::Done(Ok(CombinedOutcome::Kept(held)))]),
                        cx,
                    );
                } else {
                    v.controls.combine_page.as_mut().unwrap().kept = Some(held);
                    match exit {
                        "save" => v.combine_write_kept(copy.clone(), cx),
                        "close" => v.close_confirmed(cx),
                        _ => v.combine_discard_kept(cx),
                    }
                }
            });
            cx.run_until_parked();
            // Close, Cancel and Save As all finish with the proof still outstanding.
            assert!(
                scratch.exists() && folder.join("manifest.json").exists(),
                "{exit}"
            );
            view.read_with(cx, |v, _| assert!(!v.combine_has_kept(), "{exit}"));
            if exit == "save" {
                assert_eq!(fs::read(&copy).unwrap(), bytes);
            }
            release.send(()).unwrap();
            cx.run_until_parked();
            assert!(!scratch.exists(), "{exit}");
            if exit == "unknown" {
                assert_eq!(fs::read(folder.join("r1.pdf")).unwrap(), b"different work");
                assert!(folder.join("manifest.json").exists());
            } else {
                assert!(!folder.exists(), "{exit}");
            }
        }
        assert_eq!(fs::read(copy).unwrap(), bytes);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn combine_reuses_a_manifestless_id_only_for_identical_bytes() {
        use std::fs;
        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(&dir.path().join("store")).unwrap();
        let bytes = crate::whiteboard::build_blank_pdf(1);
        let held = make_kept_for_test(
            &dir.path().join("scratch"),
            dir.path().join("Made.pdf"),
            store.root().to_owned(),
            vec![],
            &bytes,
        );
        let folder = store.root().join("documents").join(&held.adoption);
        fs::create_dir_all(&folder).unwrap();
        let adopt = || {
            PilotEdit::generated_in(
                &store,
                held.name.clone(),
                &held.combined.output.path,
                Some(held.adoption.clone()),
            )
        };
        let revision = folder.join("r1.pdf");
        fs::write(&revision, vec![0; bytes.len()]).unwrap();
        assert!(adopt().is_err());
        assert_eq!(fs::read(&revision).unwrap(), vec![0; bytes.len()]);
        fs::write(&revision, &bytes).unwrap();
        fs::write(folder.join("other"), b"unknown").unwrap();
        assert!(adopt().is_err());
        assert!(folder.join("other").exists());
        fs::remove_file(folder.join("other")).unwrap();
        let made = adopt().unwrap();
        assert_eq!(made.directory_id(), Some(held.adoption));
        assert_eq!(fs::read(revision).unwrap(), bytes);
        made.retire(true).unwrap();
    }

    #[test]
    fn combine_initial_sync_failure_opens_the_one_committed_document() {
        use crate::store::drill::testing as hooks;
        let root = crate::store::testing::scratch("combine-initial-sync");
        let store = crate::store::Store::open(&root.join("store")).unwrap();
        let output = jobs::Output::for_test(&root.join("scratch"));
        let bytes = crate::whiteboard::build_blank_pdf(1);
        std::fs::write(&output.path, &bytes).unwrap();
        hooks::on("atomic-directory-sync", || {
            Err(std::io::ErrorKind::StorageFull.into())
        });
        let result = adopt_combined(
            &store,
            root.join("Made.pdf"),
            combine::Combined {
                output,
                pages: 1,
                losses: vec![],
            },
            vec![],
            &Stop::default(),
        );
        hooks::clear();
        let Ok(CombinedOutcome::Opened(made)) = result else {
            panic!("the manifest was committed")
        };
        assert_eq!(
            std::fs::read(&made.edits.projection().working.unwrap().path).unwrap(),
            bytes
        );
        assert_eq!(
            std::fs::read_dir(store.root().join("documents"))
                .unwrap()
                .count(),
            1
        );
        // Exit before the adoption reaches a tab or a discard can settle.
        // The next claim keeps the PDF and warns once. A tab that already
        // owns it on the following start no longer needs that warning.
        let checkpoints = crate::workspace::checkpoint::Checkpoints::new(store.clone());
        let claim = checkpoints.plan_claim().unwrap();
        assert!(claim.recovered_combine);
        assert_eq!(claim.documents(), 1);
        checkpoints.write("w-1", &claim.windows[0]).unwrap();
        assert!(!checkpoints.plan_claim().unwrap().recovered_combine);
        assert_eq!(
            std::fs::read(&made.edits.projection().working.unwrap().path).unwrap(),
            bytes
        );
        made.edits.retire(true).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn combine_retry_reuses_only_its_verified_first_manifest() {
        let root = crate::store::testing::scratch("combine-same-id");
        let store = crate::store::Store::open(&root.join("store")).unwrap();
        let bytes = crate::whiteboard::build_blank_pdf(1);
        let kept = make_kept_for_test(
            &root.join("scratch"),
            root.join("Made.pdf"),
            store.root().to_owned(),
            vec![],
            &bytes,
        );
        let adopt = || {
            PilotEdit::generated_in(
                &store,
                kept.name.clone(),
                &kept.combined.output.path,
                Some(kept.adoption.clone()),
            )
        };
        let first = adopt().unwrap();
        let id = first.directory_id().unwrap();
        drop(first);
        // A later read can see a complete manifest with the wrong revision bytes.
        let revision = store.root().join("documents").join(&id).join("r1.pdf");
        std::fs::write(&revision, vec![0; bytes.len()]).unwrap();
        assert!(adopt().is_err());
        std::fs::write(&revision, &bytes).unwrap();
        let joined = adopt().unwrap();
        assert_eq!(joined.directory_id().as_deref(), Some(id.as_str()));
        assert_eq!(
            std::fs::read_dir(store.root().join("documents"))
                .unwrap()
                .count(),
            1
        );
        joined.retire(true).unwrap();
        drop(kept);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn combine_refusal_at_revision_copy() {
        check_combine_retry("revision-copy", std::io::ErrorKind::StorageFull);
    }

    #[test]
    fn combine_refusal_at_file_sync() {
        check_combine_retry("revision-file-sync", std::io::ErrorKind::StorageFull);
    }

    #[test]
    fn combine_refusal_at_manifest_write() {
        check_combine_retry("manifest-temp-written", std::io::ErrorKind::StorageFull);
    }

    #[test]
    fn combine_refusal_at_directory_sync() {
        check_combine_retry("revision-directory-sync", std::io::ErrorKind::StorageFull);
    }

    #[test]
    fn combine_refusal_at_generic_io_error() {
        check_combine_retry("revision-file-sync", std::io::ErrorKind::Other);
    }

    fn check_combine_retry(point: &'static str, kind: std::io::ErrorKind) {
        use crate::store::drill::testing as hooks;
        let root = crate::store::testing::scratch("combine-refusal-points");
        let store = crate::store::Store::open(&root.join("store")).unwrap();
        let pdf_bytes = crate::whiteboard::build_blank_pdf(1);
        let scratch_root = root.join("job-scratch");
        let missing_input = root.join("missing-input.pdf");

        let output = crate::jobs::Output::for_test(&scratch_root);
        std::fs::write(&output.path, &pdf_bytes).unwrap();
        let path = output.path.clone();
        let combined = combine::Combined {
            output,
            pages: 1,
            losses: Vec::new(),
        };
        hooks::on(point, move || Err(std::io::Error::from(kind)));
        let outcome = adopt_combined(
            &store,
            root.join("Combined.pdf"),
            combined,
            vec![missing_input.clone()],
            &Stop::default(),
        );
        hooks::clear();

        let Ok(CombinedOutcome::Kept(kept)) = outcome else {
            panic!("expected Kept on {point} ({kind:?})");
        };
        assert!(
            path.exists(),
            "scratch must stay intact after refusal at {point}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), pdf_bytes);
        assert_eq!(kept.size_bytes, Some(pdf_bytes.len() as u64));
        assert_eq!(kept.folder, store.root());
        let documents = store.root().join("documents");
        assert_eq!(
            std::fs::read_dir(&documents).unwrap().count(),
            0,
            "failed store creation at {point} must not leave partial store dir"
        );

        // Retry using the kept `Combined` succeeds without re-running the engine.
        let edits = PilotEdit::generated_in(
            &store,
            kept.name.clone(),
            &kept.combined.output.path,
            Some(kept.adoption.clone()),
        )
        .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), pdf_bytes);
        let _ = edits.retire(true);
        drop(kept);
        assert!(
            !path.exists(),
            "dropping the last Combined holder removes scratch"
        );

        let _ = std::fs::remove_dir_all(root);
    }

    // The job and the store can be on different devices. Limit the store alone to a small
    // private image so the copy really runs out of room, then retry with the same output.
    #[cfg(target_os = "macos")]
    #[test]
    fn combine_on_a_full_second_volume_keeps_the_only_copy_for_retry() {
        use std::{fs, os::unix::fs::MetadataExt};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let volume = root.join("volume");
        fs::create_dir(&volume).unwrap();
        let mounted = crate::store::testing::MountedDiskImage::create_and_attach(
            &root.join("store.dmg"),
            &volume,
            "FAT32",
        );
        assert_ne!(
            fs::metadata(root).unwrap().dev(),
            fs::metadata(&volume).unwrap().dev()
        );
        let store = crate::store::Store::open(&volume.join("store")).unwrap();
        let input = root.join("input.pdf");
        let original = crate::whiteboard::build_blank_pdf(1);
        fs::write(&input, &original).unwrap();
        let output = jobs::Output::for_test(&root.join("scratch"));
        let mut pdf = original.clone();
        let tail = pdf.split_off(pdf.windows(9).position(|s| s == b"startxref").unwrap());
        pdf.resize(2 * 1024 * 1024, b' ');
        pdf.extend_from_slice(&tail);
        fs::write(&output.path, &pdf).unwrap();
        let free = crate::store::installed::available_space(&volume).unwrap();
        assert!((3..=40).contains(&(free / (1024 * 1024))));
        let filler = volume.join("filler");
        fs::write(&filler, vec![1; free as usize - 1024 * 1024]).unwrap();
        let result = adopt_combined(
            &store,
            root.join("Combined.pdf"),
            combine::Combined {
                output,
                pages: 1,
                losses: Vec::new(),
            },
            vec![input.clone()],
            &Stop::default(),
        );
        let Ok(CombinedOutcome::Kept(kept)) = result else {
            panic!("running out of space on another device must return the finished PDF");
        };
        assert_eq!(fs::read(&kept.combined.output.path).unwrap(), pdf);
        assert_eq!(fs::read(&input).unwrap(), original);
        fs::remove_file(filler).unwrap();
        let edits = PilotEdit::generated_in(
            &store,
            kept.name,
            &kept.combined.output.path,
            Some(kept.adoption.clone()),
        )
        .unwrap();
        assert_eq!(fs::read(&edits.working().unwrap().path).unwrap(), pdf);
        assert_eq!(fs::read(&input).unwrap(), original);
        let _ = edits.retire(true);
        mounted.detach();
    }

    /// Proves kept Combine results survive refusal at revision copy, file sync, and manifest write,
    /// refuse overwriting original inputs, retry without running the engine again once space is
    /// free, and Save As elsewhere.
    #[gpui::test]
    fn stopped_combine_retry_keeps_scratch_and_allows_confirmed_close(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::workspace::close::{Confirmations, Decision, Scope};
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("combine-stop-retry", cx);
        let store = crate::store::Store::open(&dir.join("store")).unwrap();
        let bytes = crate::whiteboard::build_blank_pdf(1);
        for close in [false, true] {
            let held = make_kept_for_test(
                &dir.join("scratch"),
                dir.join("Made.pdf"),
                store.root().to_owned(),
                vec![],
                &bytes,
            );
            let path = held.combined.output.path.clone();
            let folder = store.root().join("documents").join(&held.adoption);
            view.update_in(cx, |viewer, window, cx| {
                viewer.document = None;
                viewer.status = crate::viewport::Status::Empty;
                cx.global_mut::<session::Session>().store = Some(store.clone());
                viewer.open_combine_page(window, cx);
                viewer.combine_add_paths(vec![dir.join("input.pdf")], cx);
                viewer.controls.combine_page.as_mut().unwrap().kept = Some(held);
                viewer.combine_retry_kept(cx);
                assert!(viewer.overlay(window, cx).is_some());
                assert_eq!(
                    viewer.may_close(Scope::Quit, false, &Confirmations::default(), window, cx),
                    Decision::Blocked
                );
                viewer.stop_kept_action(cx);
                assert_eq!(
                    viewer.may_close(Scope::Quit, false, &Confirmations::default(), window, cx),
                    Decision::Prompted
                );
                viewer.activate_row(usize::from(close), 1, window, cx);
                if close {
                    viewer.close_confirmed(cx);
                }
                assert!(path.exists());
            });
            cx.run_until_parked();
            if !close {
                assert_eq!(std::fs::read(&path).unwrap(), bytes);
                view.update(cx, |viewer, cx| viewer.combine_discard_kept(cx));
                cx.run_until_parked();
            }
            assert!(!path.exists() && !folder.exists());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn stopped_kept_copy_preserves_both_files_and_allows_confirmed_close(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::workspace::close::{Confirmations, Decision, Scope};
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("combine-stop-copy", cx);
        let target = dir.join("copy.pdf");
        std::fs::write(&target, b"prior file").unwrap();
        let bytes = crate::whiteboard::build_blank_pdf(1);
        let path = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let folder = dir.join("store");
                cx.global_mut::<session::Session>().store =
                    Some(crate::store::Store::open(&folder).unwrap());
                viewer.document = None;
                viewer.status = crate::viewport::Status::Empty;
                viewer.open_combine_page(window, cx);
                viewer.combine_add_paths(vec![dir.join("input.pdf")], cx);
                let held = make_kept_for_test(
                    &dir.join("scratch"),
                    dir.join("Made.pdf"),
                    folder,
                    vec![],
                    &bytes,
                );
                let path = held.combined.output.path.clone();
                viewer.controls.combine_page.as_mut().unwrap().kept = Some(held);
                viewer.combine_write_kept(target.clone(), cx);
                assert!(viewer.overlay(window, cx).is_some());
                assert_eq!(
                    viewer.may_close(Scope::Quit, false, &Confirmations::default(), window, cx),
                    Decision::Blocked
                );
                viewer.stop_kept_action(cx);
                viewer.combine_discard_kept(cx);
                assert!(path.exists());
                for scope in [Scope::Tab, Scope::Quit, Scope::UpdateRestart] {
                    assert_eq!(
                        viewer.may_close(scope, false, &Confirmations::default(), window, cx),
                        Decision::Prompted
                    );
                    viewer.activate_row(0, 1, window, cx);
                }
                path
            })
        });
        cx.run_until_parked();
        assert_eq!(std::fs::read(&target).unwrap(), b"prior file");
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        view.update(cx, |viewer, cx| viewer.combine_discard_kept(cx));
        cx.run_until_parked();
        assert!(!path.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn kept_combine_result_retries_without_recalculating_and_saves_elsewhere(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::store::drill::testing as hooks;
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("combine-kept-flow", cx);
        let original = dir.join("source.pdf");
        let original_bytes = b"%PDF-1.7\noriginal-input-must-not-change\n";
        std::fs::write(&original, original_bytes).unwrap();
        let finished_bytes = crate::whiteboard::build_blank_pdf(1);
        let scratch_root = dir.join("job-scratch");

        let (kept_path, kept_scratch_dir, store_root) = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let store_root = dir.join("store");
                cx.global_mut::<session::Session>().store =
                    Some(crate::store::Store::open(&store_root).unwrap());
                viewer.document = None;
                viewer.status = crate::viewport::Status::Empty;
                viewer.open_combine_page(window, cx);
                viewer.combine_add_paths(vec![original.clone()], cx);
                let stop = Stop::default();
                viewer.controls.combine_page.as_mut().unwrap().running =
                    Some((stop, Progress::new(1), 0));

                let kept = make_kept_for_test(
                    &scratch_root,
                    dir.join("Combined.pdf"),
                    store_root.clone(),
                    vec![original.clone()],
                    &finished_bytes,
                );
                let kept_path = kept.combined.output.path.clone();
                let kept_scratch_dir = kept_path.parent().unwrap().to_path_buf();
                viewer.combine_event(Ran::Done(Ok(CombinedOutcome::Kept(kept))), cx);

                assert!(viewer.combine_busy());
                assert!(viewer.combine_has_kept());
                assert!(viewer.overlay(window, cx).is_some());
                // Switching away or closing Combine page directly cannot silently drop the kept result.
                viewer.close_combine_page(window, cx);
                viewer.open_settings_page(window, cx);
                viewer.open_task_manager_page(window, cx);
                assert!(viewer.is_combine_page());
                assert!(viewer.combine_has_kept());

                // Save As over an original input file is refused and leaves both original and kept intact.
                viewer.combine_write_kept(original.clone(), cx);
                assert!(viewer.combine_has_kept());
                assert_eq!(std::fs::read(&original).unwrap(), original_bytes);
                assert_eq!(std::fs::read(&kept_path).unwrap(), finished_bytes);

                (kept_path, kept_scratch_dir, store_root)
            })
        });

        cx.run_until_parked();
        view.read_with(cx, |viewer, _| {
            assert!(viewer.combine_has_kept());
            assert_eq!(std::fs::read(&original).unwrap(), original_bytes);
        });
        // Retry fails at each store refusal stage and keeps the finished PDF intact.
        for point in [
            "revision-copy",
            "revision-file-sync",
            "manifest-temp-written",
        ] {
            hooks::on(point, || {
                Err(std::io::Error::from(std::io::ErrorKind::StorageFull))
            });
            cx.update(|_, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.combine_retry_kept(cx);
                    viewer.combine_discard_kept(cx);
                    viewer.combine_retry_kept(cx);
                    assert!(viewer.combine_has_kept());
                });
            });
            cx.run_until_parked();
            hooks::clear();
            view.read_with(cx, |viewer, _| {
                assert!(
                    viewer.combine_has_kept(),
                    "failed retry at {point} must keep the finished result"
                );
                assert_eq!(std::fs::read(&kept_path).unwrap(), finished_bytes);
                assert_eq!(std::fs::read(&original).unwrap(), original_bytes);
            });
        }

        // Remove the input before retry to prove Retry never re-runs the engine.
        std::fs::remove_file(&original).unwrap();
        let opened_count = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let opened_clone = opened_count.clone();
        let _sub = cx.update(|_, cx| {
            cx.subscribe(&view, move |_, event: &crate::viewport::TabEvent, _| {
                if matches!(event, crate::viewport::TabEvent::OpenDocument { .. }) {
                    opened_clone.set(opened_clone.get() + 1);
                }
            })
        });
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.combine_retry_kept(cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(
            opened_count.get(),
            1,
            "retry must open the combined document without running the engine again"
        );
        assert!(
            !kept_scratch_dir.exists(),
            "job scratch must be removed once accepted"
        );

        // Restore input and verify Save As elsewhere writes the exact bytes and cleans scratch.
        std::fs::write(&original, original_bytes).unwrap();
        let elsewhere = dir.join("other-volume").join("SavedElsewhere.pdf");
        std::fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
        let kept2_scratch = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_combine_page(window, cx);
                viewer.combine_add_paths(vec![original.clone()], cx);
                let kept2 = make_kept_for_test(
                    &scratch_root,
                    dir.join("Combined2.pdf"),
                    store_root.clone(),
                    vec![original.clone()],
                    &finished_bytes,
                );
                let scratch_dir = kept2.combined.output.path.parent().unwrap().to_path_buf();
                viewer.controls.combine_page.as_mut().unwrap().kept = Some(kept2);
                viewer.combine_write_kept(elsewhere.clone(), cx);
                scratch_dir
            })
        });
        cx.run_until_parked();
        assert_eq!(std::fs::read(&elsewhere).unwrap(), finished_bytes);
        assert!(
            !kept2_scratch.exists(),
            "job scratch must be cleaned after Save As succeeds"
        );
        assert_eq!(std::fs::read(&original).unwrap(), original_bytes);

        let _ = std::fs::remove_dir_all(dir);
    }

    /// Proves closing the tab, quitting, or a planned update restart while a Combine result is
    /// kept asks once before discarding, leaves the result whole on Cancel, blocks while a retry
    /// is actively running, cleans up scratch on confirmed discard, and leaves originals untouched.
    #[gpui::test]
    fn closing_tab_or_quitting_with_kept_combine_prompts_and_keeps_originals(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::viewport::controls::RestartState;
        use crate::workspace::close::{Confirmations, Decision, Scope};

        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("combine-kept-close", cx);
        let original = dir.join("input.pdf");
        let original_bytes = b"%PDF-1.7\noriginal-unchanged\n";
        std::fs::write(&original, original_bytes).unwrap();
        let scratch_root = dir.join("job-scratch");

        let (kept_path, kept_scratch_dir) = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.document = None;
                viewer.status = crate::viewport::Status::Empty;
                viewer.open_combine_page(window, cx);
                viewer.combine_add_paths(vec![original.clone()], cx);
                let kept = make_kept_for_test(
                    &scratch_root,
                    dir.join("Combined.pdf"),
                    dir.join("store"),
                    vec![original.clone()],
                    &crate::whiteboard::build_blank_pdf(1),
                );
                let kept_path = kept.combined.output.path.clone();
                let scratch_dir = kept_path.parent().unwrap().to_path_buf();
                viewer.controls.combine_page.as_mut().unwrap().kept = Some(kept);

                // While a retry is actively in flight, close and restart wait cleanly.
                viewer.controls.combine_page.as_mut().unwrap().kept_action =
                    Some(KeptAction::Retrying(Stop::default()));
                assert_eq!(viewer.restart_state(cx), RestartState::Busy);
                assert_eq!(
                    viewer.may_close(Scope::Tab, false, &Confirmations::default(), window, cx),
                    Decision::Blocked
                );
                viewer.controls.combine_page.as_mut().unwrap().kept_action = None;

                // Idle kept result allows planned update restart to ask once (not silently block).
                assert_eq!(viewer.restart_state(cx), RestartState::Ready);
                let update_decision = viewer.may_close(
                    Scope::UpdateRestart,
                    false,
                    &Confirmations::default(),
                    window,
                    cx,
                );
                assert_eq!(update_decision, Decision::Prompted);
                viewer.activate_row(0, 1, window, cx);
                assert!(viewer.controls.dialog.is_none());
                assert!(viewer.combine_has_kept());
                assert!(kept_path.exists());

                // Closing the tab prompts with the kept-result copy.
                let decision =
                    viewer.may_close(Scope::Tab, false, &Confirmations::default(), window, cx);
                assert_eq!(decision, Decision::Prompted);
                let Some(crate::viewport::controls::Dialog {
                    panel: crate::viewport::controls::Panel::ConfirmClose { changes, .. },
                    ..
                }) = viewer.controls.dialog.as_ref()
                else {
                    panic!("expected ConfirmClose dialog");
                };
                let (title, body) = viewer.confirm_stop_copy(changes, cx);
                assert_eq!(title, text(cx, "combinePdf.keptClosingTitle"));
                assert_eq!(body, text(cx, "combinePdf.keptClosingDescription"));

                // Cancel keeps the kept result alive.
                viewer.activate_row(0, 1, window, cx);
                assert!(viewer.controls.dialog.is_none());
                assert!(viewer.combine_has_kept());
                assert!(kept_path.exists());

                // Quitting also prompts instead of silently throwing away the finished file.
                let quit_decision =
                    viewer.may_close(Scope::Quit, false, &Confirmations::default(), window, cx);
                assert_eq!(quit_decision, Decision::Prompted);

                viewer.activate_row(0, 1, window, cx);
                assert!(viewer.combine_has_kept());
                assert!(kept_path.exists());
                assert_eq!(
                    viewer.may_close(Scope::Quit, false, &Confirmations::default(), window, cx),
                    Decision::Prompted
                );
                viewer.activate_row(1, 1, window, cx);
                viewer.controls.combine_page = None;
                (kept_path, scratch_dir)
            })
        });

        assert!(!kept_path.exists());
        assert!(!kept_scratch_dir.exists());
        assert_eq!(std::fs::read(&original).unwrap(), original_bytes);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Proves crash recovery (startup sweep) cleans orphaned kept-result scratch without touching
    /// live kept scratch or original files, and two windows keep independent single owners.
    #[gpui::test]
    fn crash_sweep_and_two_windows_keep_single_owner_and_unchanged_originals(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("book.pdf");
        let original_bytes = b"%PDF-1.7\noriginal-book\n";
        std::fs::write(&original, original_bytes).unwrap();
        let scratch_root = dir.path().join("job-scratch");

        // 1. Live kept scratch stays protected by its .evb-owner lock while a crashed process's
        //    unlocked scratch is cleaned up by the existing startup sweep.
        let kept1 = make_kept_for_test(
            &scratch_root,
            dir.path().join("One.pdf"),
            dir.path().join("store"),
            vec![original.clone()],
            b"%PDF-1.7\nwindow-1-output\n",
        );
        let live_dir = kept1.combined.output.path.parent().unwrap().to_path_buf();

        let crashed_dir =
            scratch_root.join(format!("{}999999-crashed", crate::jobs::scratch::PREFIX));
        std::fs::create_dir_all(&crashed_dir).unwrap();
        std::fs::write(crashed_dir.join(crate::jobs::scratch::OWNER_FILE), b"").unwrap();
        std::fs::write(
            crashed_dir.join("output.pdf"),
            b"%PDF-1.7\ncrashed-output\n",
        )
        .unwrap();

        crate::jobs::scratch::sweep(&scratch_root);
        assert!(
            live_dir.exists(),
            "startup sweep must never delete a live kept result"
        );
        assert!(
            !crashed_dir.exists(),
            "startup sweep must clean up a crashed process's orphaned kept scratch"
        );
        assert_eq!(std::fs::read(&original).unwrap(), original_bytes);

        // 2. Two windows: moving a kept Combine page does not duplicate its OwnedScratch, and
        //    a second window's kept Combine page owns an independent scratch directory.
        let kept2 = make_kept_for_test(
            &scratch_root,
            dir.path().join("Two.pdf"),
            dir.path().join("store"),
            vec![original.clone()],
            b"%PDF-1.7\nwindow-2-output\n",
        );
        let win2_dir = kept2.combined.output.path.parent().unwrap().to_path_buf();
        assert_ne!(live_dir, win2_dir);

        let store = crate::store::Store::open(&dir.path().join("store")).unwrap();
        crate::viewport::tab::tests::install(cx, Some(dir.path().to_path_buf()), Some(store));
        cx.update(crate::field::install);
        let win1 = cx.add_window(|window, cx| {
            Viewer::tab(
                crate::viewport::tab::tests::test_options(),
                crate::viewport::TabSeed::default(),
                window,
                cx,
            )
        });
        let win2 = cx.add_window(|window, cx| {
            Viewer::tab(
                crate::viewport::tab::tests::test_options(),
                crate::viewport::TabSeed::default(),
                window,
                cx,
            )
        });
        assert_eq!(cx.read(|cx| cx.windows().len()), 2);
        win1.update(cx, |viewer, window, cx| {
            viewer.open_combine_page(window, cx);
            viewer.controls.combine_page.as_mut().unwrap().kept = Some(kept1);
            // Busy kept Combine page cannot be moved to another window, and moved() never clones kept.
            assert!(viewer.combine_busy());
            assert!(viewer.snapshot(cx).is_none());
        })
        .unwrap();
        win2.update(cx, |viewer, window, cx| {
            viewer.open_combine_page(window, cx);
            viewer.controls.combine_page.as_mut().unwrap().kept = Some(kept2);
            // Discarding in Window 2 removes only Window 2's scratch; Window 1 stays intact.
            viewer.combine_discard_kept(cx);
            assert!(!viewer.combine_has_kept());
        })
        .unwrap();
        cx.run_until_parked();
        assert!(
            !win2_dir.exists(),
            "window 2 scratch must be removed on discard"
        );
        assert!(
            live_dir.exists(),
            "discarding in window 2 must not disturb window 1's kept result"
        );
        assert_eq!(std::fs::read(&original).unwrap(), original_bytes);

        win1.update(cx, |viewer, _, cx| {
            viewer.combine_discard_kept(cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(!live_dir.exists());
        assert_eq!(std::fs::read(&original).unwrap(), original_bytes);
    }

    #[gpui::test]
    fn kept_combine_save_as_carries_content_loss_notice_once_on_success(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("combine-kept-save-as-losses", cx);
        let original = dir.join("source.pdf");
        let original_bytes = b"%PDF-1.7\noriginal-input\n";
        std::fs::write(&original, original_bytes).unwrap();
        let finished_bytes = crate::whiteboard::build_blank_pdf(1);
        let scratch_root = dir.join("job-scratch");
        let losses = vec![
            combine::FileLoss {
                file: "scan.djvu".into(),
                lost: combine::Lost::Text(vec![2, 5]),
            },
            combine::FileLoss {
                file: "form.pdf".into(),
                lost: combine::Lost::Submit,
            },
            combine::FileLoss {
                file: "bundle.pdf".into(),
                lost: combine::Lost::Attachments,
            },
        ];

        let emitted: std::rc::Rc<std::cell::RefCell<Vec<Vec<combine::FileLoss>>>> =
            std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let emitted_clone = emitted.clone();
        let _sub = cx.update(|_, cx| {
            cx.subscribe(&view, move |_, event: &crate::viewport::TabEvent, _| {
                if let crate::viewport::TabEvent::CombineLost(lost) = event {
                    emitted_clone.borrow_mut().push(lost.clone());
                }
            })
        });

        let store_root = dir.join("store");
        let kept_with_losses = |losses: Vec<combine::FileLoss>, name: &str| {
            let output = crate::jobs::Output::for_test(&scratch_root);
            std::fs::write(&output.path, &finished_bytes).unwrap();
            let combined = combine::Combined {
                output,
                pages: 2,
                losses,
            };
            KeptCombined {
                adoption: crate::store::fsio::random_uuid(),
                combined: Arc::new(combined),
                name: dir.join(name),
                folder: store_root.clone(),
                size_bytes: Some(finished_bytes.len() as u64),
                inputs: vec![original.clone()],
                run: Stop::default().run(),
            }
        };

        cx.update(|window, cx| {
            cx.global_mut::<session::Session>().store =
                Some(crate::store::Store::open(&store_root).unwrap());
            view.update(cx, |viewer, cx| {
                viewer.document = None;
                viewer.status = crate::viewport::Status::Empty;
                viewer.open_combine_page(window, cx);
                viewer.combine_add_paths(vec![original.clone()], cx);
                viewer.controls.combine_page.as_mut().unwrap().kept =
                    Some(kept_with_losses(losses.clone(), "Combined.pdf"));
                // Refused Save As over a protected input must NOT emit losses and keeps them intact.
                viewer.combine_write_kept(original.clone(), cx);
            });
        });
        cx.run_until_parked();
        assert!(
            emitted.borrow().is_empty(),
            "failed Save As must not emit content-loss notice"
        );
        view.read_with(cx, |viewer, _| {
            let kept = viewer
                .controls
                .combine_page
                .as_ref()
                .and_then(|page| page.kept.as_ref())
                .expect("kept result survives failed Save As");
            assert_eq!(kept.combined.losses, losses);
        });

        // Successful Save As emits the exact loss list once.
        let elsewhere = dir.join("healthy-volume").join("SavedWithLosses.pdf");
        std::fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.combine_write_kept(elsewhere.clone(), cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(std::fs::read(&elsewhere).unwrap(), finished_bytes);
        assert_eq!(
            emitted.borrow().as_slice(),
            std::slice::from_ref(&losses),
            "successful Save As must emit the exact content-loss list once"
        );

        // A kept result with no losses emits no CombineLost notice on Save As.
        let clean_target = dir.join("healthy-volume").join("SavedClean.pdf");
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_combine_page(window, cx);
                viewer.controls.combine_page.as_mut().unwrap().kept =
                    Some(kept_with_losses(Vec::new(), "Clean.pdf"));
                viewer.combine_write_kept(clean_target.clone(), cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(std::fs::read(&clean_target).unwrap(), finished_bytes);
        assert_eq!(
            emitted.borrow().len(),
            1,
            "clean kept Save As must not emit CombineLost"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn combine_run_settles_empty_and_missing_rows_off_ui_thread_before_invoking_engine(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("combine-early-admission", cx);
        let store = crate::store::Store::open(&dir.join("profile")).unwrap();
        let valid_pdf = dir.join("valid.pdf");
        let empty_tif = dir.join("empty.tif");
        let missing_png = dir.join("missing.png");
        let valid_bytes = crate::whiteboard::build_blank_pdf(1);
        std::fs::write(&valid_pdf, &valid_bytes).unwrap();
        std::fs::write(&empty_tif, b"").unwrap();

        // 1. All queued rows are empty or missing, and Combine is clicked before probes finish:
        //    off-thread admission refuses both rows cleanly without invoking the engine or
        //    showing a combine failure error.
        cx.update(|window, cx| {
            cx.global_mut::<session::Session>().store = Some(store.clone());
            view.update(cx, |viewer, cx| {
                viewer.document = None;
                viewer.status = crate::viewport::Status::Empty;
                viewer.open_combine_page(window, cx);
                viewer.combine_add_paths(vec![empty_tif.clone(), missing_png.clone()], cx);
                let page = viewer.controls.combine_page.as_mut().unwrap();
                page.stop_probes();
                assert!(page.files.iter().all(|f| f.size.is_none()));
                viewer.combine_run(cx);
                assert!(viewer.combine_running());
            });
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while view.read_with(cx, |viewer, _| viewer.combine_running()) {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(100));
            cx.run_until_parked();
            assert!(
                std::time::Instant::now() < deadline,
                "early admission for empty/missing rows did not finish"
            );
            std::thread::yield_now();
        }
        cx.run_until_parked();
        view.read_with(cx, |viewer, _| {
            let page = viewer.controls.combine_page.as_ref().unwrap();
            assert!(
                page.files.is_empty(),
                "empty and missing rows must be removed before Combine starts"
            );
            assert_eq!(page.skipped, 2);
            let notice = page
                .notice
                .as_ref()
                .expect("skipped warning notice must be shown");
            assert!(
                notice.error_id.is_none(),
                "refused empty/missing rows must show a skipped warning, not a combine failure"
            );
        });

        // 2. Mixed queue `[valid.pdf, empty.tif, missing.png]` with probes stopped (no page count
        //    and no sizes yet): pressing Combine immediately settles sizes and refuses the empty
        //    and missing rows off-thread before invoking Combine on `valid.pdf` alone.
        let opened_count = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let opened_clone = opened_count.clone();
        let _sub = cx.update(|_, cx| {
            cx.subscribe(&view, move |_, event: &crate::viewport::TabEvent, _| {
                if matches!(event, crate::viewport::TabEvent::OpenDocument { .. }) {
                    opened_clone.set(opened_clone.get() + 1);
                }
            })
        });
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.combine_add_paths(
                    vec![valid_pdf.clone(), empty_tif.clone(), missing_png.clone()],
                    cx,
                );
                let page = viewer.controls.combine_page.as_mut().unwrap();
                page.stop_probes();
                assert!(page.files.iter().all(|f| f.size.is_none()));
                assert!(
                    page.files
                        .iter()
                        .all(|f| matches!(f.probe, ProbeState::Reading))
                );
                viewer.combine_run(cx);
                assert!(viewer.combine_running());
            });
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while view.read_with(cx, |viewer, _| viewer.combine_running()) {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(100));
            cx.run_until_parked();
            assert!(
                std::time::Instant::now() < deadline,
                "mixed early Combine run did not finish"
            );
            std::thread::yield_now();
        }
        cx.run_until_parked();
        view.read_with(cx, |viewer, _| {
            let page = viewer.controls.combine_page.as_ref().unwrap();
            assert_eq!(page.skipped, 2);
            if opened_count.get() == 1 {
                // When the real engine is present, Combine succeeded using only `valid.pdf`.
                assert!(page.files.is_empty());
            } else {
                // Even without the engine binary in unit tests, `empty.tif` and `missing.png`
                // were already removed and `valid.pdf` was sized before invoking Combine.
                assert_eq!(page.file_names(), vec!["valid.pdf"]);
                assert_eq!(page.files[0].size, Some(valid_bytes.len() as u64));
            }
        });

        let _ = std::fs::remove_dir_all(dir);
    }
}
