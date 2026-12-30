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
    jobs::{self, Stop, files},
    pilot_edit::{
        PilotEdit,
        combine::{self, Checked},
        combine_progress::{self, Progress},
    },
    shell::{
        catalog::Strings,
        icons,
        settings::Settings,
        theme::{KeyboardControl, Theme},
    },
    store::reach,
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
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const CHECKS_AT_ONCE: Duration = Duration::from_millis(100);
pub(super) const COMBINE_NARROW_WIDTH: f32 = 520.0;

/// One queued input file in the Combine workbench.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::viewport) struct CombineFile {
    pub id: u64,
    pub path: PathBuf,
    pub name: String,
    /// Unknown until it is read off the UI thread.
    pub size: Option<u64>,
    /// Asked after the size, and never needed to combine.
    checked: Option<Checked>,
    pub is_image: bool,
    /// Sent by the file manager, in no useful order.
    sent: bool,
    picked: Option<u64>,
}

/// A generated PDF ready to open.
pub(in crate::viewport) struct CombinedResult {
    edits: PilotEdit,
    name: PathBuf,
    pages: u64,
    losses: Vec<combine::FileLoss>,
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
    /// Unknown endings need a header read. Keep batches in drop order; dropping
    /// the page or clearing the list cancels delivery of the whole chain.
    probing: Option<(usize, gpui::Task<()>)>,
    /// The files being checked now.
    checking: Option<gpui::Task<()>>,
    match_widths: bool,
    /// Another page of the tab is shown over the list.
    is_away: bool,
    /// The active run and where it is.
    running: Option<(Stop, Progress)>,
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
    }
}

type Additions = (usize, Vec<(u64, PathBuf)>);

type Ran = combine_progress::Ran<Box<Result<CombinedResult, Option<Error>>>>;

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

fn prepare(paths: Vec<PathBuf>) -> Vec<Option<CombineFile>> {
    paths
        .into_iter()
        .map(|path| {
            let size = std::fs::metadata(&path).ok()?.len();
            if size == 0 {
                return None;
            }
            let format = crate::application::format(&path)?;
            Some(CombineFile {
                id: 0,
                is_image: combine::image_format(format),
                name: path.file_name()?.to_string_lossy().into_owned(),
                path,
                size: Some(size),
                checked: None,
                sent: false,
                picked: None,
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
            probing: None,
            checking: None,
            match_widths: true,
            is_away: false,
            running: None,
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
        page.match_widths = self.match_widths;
        page.selected = self.selected;
        page.reordered = self.reordered;
        // The toast keeps its id, so the next one cannot take over its countdown.
        page.notice = self.notice.clone();
        page.next_notice_seq = self.next_notice_seq;
        page
    }

    pub(super) fn pending_sizes(&self) -> Vec<(u64, PathBuf)> {
        self.files
            .iter()
            .filter(|file| file.size.is_none())
            .map(|file| (file.id, file.path.clone()))
            .collect()
    }

    pub(super) fn has_files(&self) -> bool {
        !self.files.is_empty()
    }

    pub(in crate::viewport) fn is_running(&self) -> bool {
        self.running.is_some()
    }

    pub(in crate::viewport) fn is_busy(&self) -> bool {
        self.is_running()
    }

    pub(in crate::viewport) fn stop(&self) {
        if let Some((stop, _)) = &self.running {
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

    /// Adds files with known endings to the queue without touching the disk; sizes arrive later via
    /// `set_sizes`. Returns the number of skipped inputs and the files to measure.
    pub(super) fn add_paths(&mut self, paths: Vec<PathBuf>, strings: &Strings) -> Additions {
        if self.is_busy() {
            return (0, Vec::new());
        }
        let mut skipped = 0usize;
        let mut added = Vec::new();
        for path in paths {
            if crate::application::ending(&path).is_none() {
                skipped += 1;
                continue;
            }
            let id = self.append(path.clone(), None).id;
            added.push((id, path));
        }
        if skipped > 0 {
            self.set_notice(strings.count("combinePdf.unsupportedFiles", skipped), false);
        }
        (skipped, added)
    }

    /// Adds files whose format and size were already read off the UI thread.
    fn add_prepared(&mut self, paths: Vec<Option<CombineFile>>, strings: &Strings) -> usize {
        if self.is_busy() {
            return 0;
        }
        self.reordered &= !self.files.is_empty();
        let skipped = paths.iter().filter(|file| file.is_none()).count();
        for mut file in paths.into_iter().flatten() {
            file.id = Self::next_file_id();
            self.files.push(file);
            self.selected.get_or_insert(0);
        }
        if skipped > 0 {
            self.set_notice(strings.count("combinePdf.unsupportedFiles", skipped), false);
        }
        skipped
    }

    fn next_file_id() -> u64 {
        // A late size must not reach a reopened page, even for the same path.
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    fn append(&mut self, path: PathBuf, size: Option<u64>) -> &mut CombineFile {
        self.reordered &= !self.files.is_empty();
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let id = Self::next_file_id();
        self.files.push(CombineFile {
            id,
            is_image: crate::pilot_edit::combine::is_image(&path),
            path,
            name,
            size,
            checked: None,
            sent: false,
            picked: None,
        });
        self.selected.get_or_insert(0);
        self.files.last_mut().unwrap()
    }

    /// Takes the sizes read for added files. An empty or missing file (size 0) leaves the queue, and the notice
    /// counts it with the `skipped` ones of the same drop. One whose size nobody could tell stays, and the run
    /// finds out. A run that already has a file keeps it and reports it by name. Returns the number of removed files.
    fn set_sizes(
        &mut self,
        sizes: Vec<(u64, Option<u64>)>,
        skipped: usize,
        strings: &Strings,
    ) -> usize {
        let mut removed = 0;
        for (id, size) in sizes {
            let Some(index) = self.files.iter().position(|file| file.id == id) else {
                continue;
            };
            self.files[index].size = size;
            if size != Some(0) || self.is_busy() {
                continue;
            }
            self.files.remove(index);
            self.drag_from = None;
            self.selected = self
                .selected
                .map(|selected| selected - usize::from(selected > index))
                .filter(|_| !self.files.is_empty())
                .map(|selected| selected.min(self.files.len() - 1));
            removed += 1;
        }
        if removed > 0 {
            let skipped = skipped + removed;
            self.set_notice(strings.count("combinePdf.unsupportedFiles", skipped), false);
        }
        removed
    }

    /// Adds files the file manager sent. It starts one process for each, and they arrive in any order,
    /// so these rows go by name among themselves. Rows the user added keep their places.
    fn add_sent(&mut self, paths: Vec<PathBuf>, strings: &Strings) -> Additions {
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
        if !self.reordered {
            self.sort_rows(|file| file.sent, |a, b| by_name(&a.path, &b.path));
        }
    }

    fn sort_rows(
        &mut self,
        include: impl Fn(&CombineFile) -> bool,
        compare: impl Fn(&CombineFile, &CombineFile) -> Ordering,
    ) {
        // The user can be choosing or dragging a row while more arrive.
        let id = |row: Option<usize>, files: &[CombineFile]| Some(files.get(row?)?.id);
        let selected = id(self.selected, &self.files);
        let dragged = id(self.drag_from, &self.files);
        let (rows, mut sent): (Vec<_>, Vec<_>) = self
            .files
            .iter()
            .enumerate()
            .filter(|(_, file)| include(file))
            .map(|(index, file)| (index, file.clone()))
            .unzip();
        sent.sort_by(compare);
        for (row, file) in rows.into_iter().zip(sent) {
            self.files[row] = file;
        }
        let row = |id: Option<u64>| {
            let id = id?;
            self.files.iter().position(|file| file.id == id)
        };
        (self.selected, self.drag_from) = (row(selected), row(dragged));
    }

    pub(super) fn clear_files(&mut self) -> bool {
        if self.is_busy() {
            return false;
        }
        self.probing = None;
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
        self.files.remove(index);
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
        // Keep the user's order even if another picture arrives after this move.
        for file in &mut self.files {
            file.picked = None;
        }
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

    #[cfg(test)]
    pub(crate) fn clear_combine_for_test(&mut self) {
        assert!(self.controls.combine_page.as_mut().unwrap().clear_files());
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
        self.controls.combine_page.as_mut().unwrap().running = Some((stop, Progress::new(2)));
    }

    pub(crate) fn is_combine_page(&self) -> bool {
        (self.controls.combine_page.as_ref()).is_some_and(|page| !page.is_away)
    }

    /// Whether files wait or are combined here, also behind another page of the tab.
    pub(crate) fn has_combine_list(&self) -> bool {
        (self.controls.combine_page.as_ref()).is_some_and(CombinePage::has_files)
    }

    /// Another page takes the place of Combine. Its list stays with the tab.
    pub(super) fn leave_combine_page(&mut self) {
        self.controls.combine_page.take_if(|page| !page.has_files());
        if let Some(page) = &mut self.controls.combine_page {
            page.is_away = true;
        }
    }

    pub(crate) fn combine_busy(&self) -> bool {
        self.controls
            .combine_page
            .as_ref()
            .is_some_and(|page| page.is_busy() || page.probing.is_some())
    }

    /// The combining that ends with this view.
    pub(super) fn combine_job(&self) -> Option<Job> {
        let (stop, _) = self.controls.combine_page.as_ref()?.running.as_ref()?;
        (!stop.stopped()).then(|| Job {
            document: 0,
            kind: JobKind::Combine,
            run: stop.run(),
        })
    }

    pub(crate) fn combine_running(&self) -> bool {
        self.controls
            .combine_page
            .as_ref()
            .is_some_and(CombinePage::is_running)
    }

    pub(crate) fn open_combine_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        self.controls.settings_page = None;
        self.controls.task_manager_page = None;
        let page = self
            .controls
            .combine_page
            .get_or_insert_with(CombinePage::new);
        page.is_away = false;
        crate::application::update::combine_shown(cx);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(super) fn close_combine_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.combine_running() {
            return;
        }
        if self.is_combine_page() {
            self.leave_combine_page();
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
        let metadata = std::fs::metadata(path).ok()?;
        (combine::combinable(path) && metadata.is_file() && metadata.len() > 0)
            .then_some(metadata.len())
    }

    /// Already checked together off the foreground thread.
    pub(crate) fn combine_admit(&mut self, files: Vec<(PathBuf, u64)>, cx: &mut Context<Self>) {
        let page = self
            .controls
            .combine_page
            .as_mut()
            .expect("idle Combine list");
        let before = page.files.len();
        for (path, size) in files {
            page.append(path, Some(size));
        }
        page.sort_sent(before);
        self.record(json!({"event": "combine-files", "skipped": 0}));
        cx.notify();
        self.check_combine_files(cx);
    }

    pub(crate) fn combine_pictures(
        &mut self,
        group: u64,
        files: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let Some(page) = self.controls.combine_page.as_mut() else {
            return;
        };
        let mut added = Vec::new();
        for path in files {
            let row = page.append(path.clone(), None);
            added.push((row.id, path));
            row.is_image = true;
            row.picked = Some(group);
        }
        let member = |file: &CombineFile| file.picked == Some(group);
        page.sort_rows(member, |a, b| by_name(&a.path, &b.path));
        self.record(json!({"event": "combine-files", "skipped": 0}));
        cx.notify();
        self.read_combine_sizes(added, 0, cx);
    }

    /// Files from outside the app: `CombinePage::add_sent`.
    pub(crate) fn combine_add_sent(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.combine_add(paths, true, cx);
    }

    fn combine_add(&mut self, paths: Vec<PathBuf>, sent: bool, cx: &mut Context<Self>) {
        let Some(page) = self.controls.combine_page.as_mut() else {
            return;
        };
        if page.is_running() {
            return;
        }
        if page.probing.is_none()
            && paths
                .iter()
                .all(|path| crate::application::ending(path).is_some())
        {
            let strings = cx.global::<Settings>().active.strings.clone();
            let (skipped, added) = if sent {
                page.add_sent(paths, &strings)
            } else {
                page.add_paths(paths, &strings)
            };
            self.record(json!({"event": "combine-files", "skipped": skipped}));
            cx.notify();
            self.read_combine_sizes(added, skipped, cx);
        } else {
            let previous = page.probing.take();
            let batch = previous.as_ref().map_or(1, |(id, _)| id + 1);
            let place = paths.first().cloned().unwrap_or_default();
            let work =
                crate::jobs::files::run(place, cx.background_executor(), move || prepare(paths));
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
                        let strings = &cx.global::<Settings>().active.strings;
                        let skipped = if sent {
                            page.add_sent_prepared(files, strings)
                        } else {
                            page.add_prepared(files, strings)
                        };
                        viewer.record(json!({"event": "combine-files", "skipped": skipped}));
                        cx.notify();
                        viewer.check_combine_files(cx);
                    });
                }),
            ));
            cx.notify();
        }
    }

    pub(super) fn read_combine_sizes(
        &self,
        added: Vec<(u64, PathBuf)>,
        skipped: usize,
        cx: &mut Context<Self>,
    ) {
        let Some((_, first)) = added.first().cloned() else {
            return;
        };
        // A slow or lost network folder must not hold the window, nor the shared workers. A drive that does not
        // answer tells no size.
        let sizes = files::run(first, cx.background_executor(), move || {
            added
                .into_iter()
                .map(|(id, path)| {
                    let file = path.clone();
                    let asked = move || match std::fs::metadata(&file) {
                        Ok(found) => Some(if found.is_file() { found.len() } else { 0 }),
                        // An error of the share or of the rights says nothing of the file. Windows also calls a
                        // share that is away "not found", but then its folder is not there either.
                        Err(error) => (crate::store::fsio::is_missing(&error)
                            && file.parent().is_some_and(Path::is_dir))
                        .then_some(0),
                    };
                    (
                        id,
                        reach::within(&path, reach::patience_for(&path), asked).flatten(),
                    )
                })
                .collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let sizes = sizes.await;
            let _ = this.update(cx, |viewer, cx| {
                if let Some(page) = viewer.controls.combine_page.as_mut() {
                    let strings = &cx.global::<Settings>().active.strings;
                    let removed = page.set_sizes(sizes, skipped, strings);
                    viewer.record(json!({"event": "combine-sizes", "removed": removed}));
                    cx.notify();
                    viewer.check_combine_files(cx);
                }
            });
        })
        .detach();
    }

    /// Counts the pages of the listed files one after another, never beside a run and, so that a long list
    /// stays quick to scroll, only while the list stands still.
    pub(super) fn check_combine_files(&mut self, cx: &mut Context<Self>) {
        let page = self.controls.combine_page.as_mut();
        let Some(page) = page.filter(|page| page.checking.is_none() && !page.is_running()) else {
            return;
        };
        let files: Vec<_> = (page.files.iter())
            .filter(|file| file.size.is_some() && file.checked.is_none())
            .map(|file| (file.id, file.path.clone()))
            .collect();
        let Some((_, first)) = files.first().cloned() else {
            return;
        };
        let work = move || {
            let started = Instant::now();
            let next = (files.into_iter()).take_while(|_| started.elapsed() < CHECKS_AT_ONCE);
            let checked = next.map(|(id, path)| {
                let (asked, patience) = (Instant::now(), reach::patience_for(&path));
                (id, combine::check(&path, &|| asked.elapsed() > patience))
            });
            checked.collect::<Vec<_>>()
        };
        let scroll = page.scroll.clone();
        page.checking = Some(cx.spawn(async move |this, cx| {
            let mut before = None;
            while before.replace(scroll.offset()) != Some(scroll.offset()) {
                cx.background_executor().timer(CHECKS_AT_ONCE).await;
            }
            let found = files::run(first, cx.background_executor(), work).await;
            let _ = this.update(cx, |viewer, cx| {
                let Some(page) = viewer.controls.combine_page.as_mut() else {
                    return;
                };
                page.checking = None;
                for (id, checked) in found {
                    if let Some(file) = page.files.iter_mut().find(|file| file.id == id) {
                        file.checked = Some(checked);
                    }
                }
                cx.notify();
                viewer.check_combine_files(cx);
            });
        }));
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
            if page.is_running() || page.probing.is_some() {
                return;
            }
            if page.files.is_empty() {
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
        let stop = Stop::default();
        let files: Vec<PathBuf> = page.files.iter().map(|f| f.path.clone()).collect();
        let match_widths = page.match_widths;
        page.running = Some((stop.clone(), Progress::new(files.len())));
        page.notice = None;
        page.checking = None;
        self.record(
            json!({"event": "combine-started", "files": files.len(), "matchWidths": match_widths}),
        );
        let (reporter, events) = combine_progress::reports(cx.background_executor().clone());
        let run = stop.clone();
        worker::run("evb-combine", move |refused| {
            let result = refused
                .map_or_else(jobs::app, Err)
                .map_err(|error| Some(Error::from(error)))
                .and_then(|supervisor| {
                    combine::combine(&supervisor, owner, &files, match_widths, &stop, &mut |at| {
                        reporter.progress(at)
                    })
                })
                .and_then(|combined| {
                    let output = &combined.output;
                    let name = combine::combined_name(&files);
                    let edits = PilotEdit::generated_in(&store, name.clone(), &output.path)
                        .map_err(Some)?;
                    // A Cancel that came while the result was being kept still wins: nothing opens.
                    if stop.stopped() {
                        let _ = edits.retire(true);
                        return Err(None);
                    }
                    Ok(CombinedResult {
                        edits,
                        name,
                        pages: combined.pages,
                        losses: combined.losses,
                    })
                });
            reporter.done(Box::new(result));
        });
        self.follow_combine(run, events, cx);
        cx.notify();
    }

    fn follow_combine(
        &self,
        run: Stop,
        mut events: impl futures::Stream<Item = Ran> + Unpin + 'static,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            use futures::StreamExt;
            while let Some(event) = events.next().await {
                let done = matches!(event, Ran::Done(_));
                let mut event = Some(event);
                let _ = this.update(cx, |viewer, cx| {
                    if viewer.combining(&run) {
                        viewer.combine_event(event.take().expect("one event"), cx);
                    }
                });
                // A run that was cancelled or whose page is gone opens nothing.
                if let Some(Ran::Done(result)) = event
                    && let Ok(unopened) = *result
                {
                    let _ = unopened.edits.retire(true);
                }
                if done {
                    return;
                }
            }
            // The worker died without a word.
            let _ = this.update(cx, |viewer, cx| {
                if viewer.combining(&run) {
                    let error = Error::new("protocol", "The combine ended without a result");
                    viewer.combine_event(Ran::Done(Box::new(Err(Some(error)))), cx);
                }
            });
        })
        .detach();
    }

    fn combining(&self, run: &Stop) -> bool {
        let page = self.controls.combine_page.as_ref();
        page.and_then(|page| page.running.as_ref())
            .is_some_and(|(stop, _)| stop.same(run))
    }

    /// The page is free again at once, with its queue as it was; the worker ends by itself.
    fn combine_cancel(&mut self, cx: &mut Context<Self>) {
        let page = self.controls.combine_page.as_mut();
        if let Some((stop, _)) = page.and_then(|page| page.running.take()) {
            stop.stop();
            self.record(json!({"event": "combine-cancelled"}));
            cx.notify();
            self.check_combine_files(cx);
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
            page.files.clear();
            page.selected = None;
            page.announcement = None;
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
                let result = *result;
                if let Some(page) = self.controls.combine_page.as_mut() {
                    page.running = None;
                }
                match result {
                    Ok(pending) => self.open_combined_result(pending, cx),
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
            }
        }
        cx.notify();
        self.check_combine_files(cx);
    }

    pub(super) fn combine_page_element(
        &self,
        page: &CombinePage,
        theme: Theme,
        scale: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let phase = page.running.as_ref().and_then(|(_, progress)| {
            let line = progress.line(&cx.global::<Settings>().active.strings);
            ui::motion::phase("combine-phase", progress.phase(), line, window, cx)
        });
        let active = &cx.global::<Settings>().active;
        let strings = &active.strings;
        let t = |key: &'static str| text(cx, key);
        let palette = crate::ui::contrast::palette(active.dark);
        let primary_fg: Hsla = gpui::rgba(palette.primary_fg).into();
        let primary_hover: Hsla = gpui::rgba(palette.primary_hover).into();
        let app_bg: Hsla = gpui::rgba(palette.bg).into();
        let layout = self.start_layout(scale, window, cx);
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
            let count_label = strings.count("combinePdf.fileCount", file_count);
            let list_title = t("combinePdf.listTitle");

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
                        .flex()
                        .flex_col()
                        .min_w_0()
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
                        .child(
                            div()
                                .id("combine-file-count")
                                .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                                .text_color(theme.muted)
                                .child(count_label),
                        ),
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
                let mut detail = file
                    .size
                    .map_or_else(String::new, |size| format_bytes(size, strings));
                let (note, is_fault) = match file.checked {
                    Some(Checked::Pages(pages)) if !file.is_image || pages > 1 => {
                        (strings.count("export.pageCount", pages), false)
                    }
                    Some(Checked::Damaged) => (t("errors.file.invalid"), true),
                    Some(Checked::NeedsPassword) => (t("errors.file.passwordPromptTitle"), true),
                    _ => Default::default(),
                };
                if !note.is_empty() {
                    detail = format!("{detail} · {note}");
                }
                let tone = if is_fault { theme.error } else { theme.muted };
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

                let remove_btn = row_icon_btn(
                    ("combine-remove", file.id),
                    "ph:x",
                    remove_label.clone(),
                    !locked,
                )
                .when(!locked, |b| {
                    b.on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                        if let Some(page) = viewer.controls.combine_page.as_mut()
                            && page.remove_file(index)
                        {
                            cx.notify();
                        }
                    }))
                });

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
                let row = div()
                    .id(("combine-row", file.id))
                    .debug_selector(move || format!("combine-row-{index}"))
                    .role(Role::ListItem)
                    .aria_label(SharedString::from(format!(
                        "{}. {} ({detail})",
                        index + 1,
                        file.name
                    )))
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
                            .child(
                                div()
                                    .text_size(px(tokens::TEXT_SIZE_META * scale))
                                    .text_color(tone)
                                    .child(detail),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .when(narrow_header, |d| d.w_full().justify_end())
                            .gap(px(2.0 * scale))
                            .child(up_btn)
                            .child(down_btn)
                            .child(remove_btn),
                    );
                list = list.child(row);
            }

            // Progress bar (only while combining).
            let progress_el = page.running.as_ref().map(|(_, progress)| {
                let detail = phase.unwrap_or_default();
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
                        .disabled(running)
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
            if running || page.probing.is_some() {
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
                    .child(ui::stop_place::StopPlace)
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                        viewer.combine_cancel(cx);
                    }))
            });

            let footer = div()
                .relative()
                .child(ui::toast::button_row())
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
                .children(progress_el)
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

fn combine_failure_notice(
    error: &Error,
    strings: &crate::shell::catalog::Strings,
) -> (String, Option<String>, Option<String>) {
    let detail = format!("[{}] {}", error.code, error.message);
    // Combine classified the engine error before replacing the message with a filename.
    if !matches!(error.code.as_str(), "input" | "online-only")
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
        let file = (!error.message.is_empty()).then(|| error.message.clone());
        let text = strings.text("errors.file.onlineOnly");
        let line = match &file {
            Some(name) => format!("{name}: {text}"),
            None => text.to_owned(),
        };
        return (line, Some(detail), file);
    }
    let failed = strings.text("combinePdf.combineFailed");
    let (file, size) = match error.code.as_str() {
        "input" => match error.message.split_once('\n') {
            Some((file, size)) => (Some(file.to_owned()), Some(size)),
            None => (Some(error.message.clone()), None),
        },
        "too-large" => (None, Some(error.message.as_str())),
        _ => (None, None),
    };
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
        page.running = Some((stop.clone(), Progress::new(2)));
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
        let empty = dir.path().join("empty.pdf");
        let unsupported = dir.path().join("notes.txt");
        std::fs::write(&a, b"%PDF-1.4\n").unwrap();
        std::fs::write(&b, b"pngbytes").unwrap();
        std::fs::write(&empty, b"").unwrap();
        std::fs::write(&unsupported, b"hello").unwrap();

        let strings = Strings::default();
        let mut page = CombinePage::new();
        assert!(page.files.is_empty());

        let (skipped, added) = page.add_paths(vec![empty, a, b, unsupported], &strings);
        assert_eq!(skipped, 1, "unsupported files must be skipped");
        assert_eq!(page.file_names(), vec!["empty.pdf", "a.pdf", "b.jp2"]);
        page.selected = Some(1);
        let sizes = added
            .into_iter()
            .zip([0, 9, 8])
            .map(|((id, _), size)| (id, Some(size)))
            .collect();
        assert_eq!(page.set_sizes(sizes, skipped, &strings), 1);
        assert_eq!(page.file_names(), vec!["a.pdf", "b.jp2"]);
        assert_eq!(page.files[0].size, Some(9));
        assert_eq!(page.selected, Some(0), "the same row stays selected");
        assert!(!page.files[0].is_image);
        assert!(page.files[1].is_image);
        assert!(
            page.notice.is_some(),
            "skipped files produce warning notice"
        );

        // Reorder and announce.
        assert!(page.move_file(1, 0, &strings));
        assert_eq!(page.file_names(), vec!["b.jp2", "a.pdf"]);
        assert!(
            page.announcement
                .as_deref()
                .is_some_and(|s| s.contains("b.jp2") && s.contains('1')),
            "reorder updates polite status announcement"
        );

        // Remove and clear.
        assert!(page.remove_file(0));
        assert_eq!(page.file_names(), vec!["a.pdf"]);
        assert!(page.clear_files());
        assert!(page.files.is_empty());
    }

    #[test]
    fn combine_ignores_sizes_read_for_a_page_since_closed() {
        let strings = Strings::default();
        let mut closed = CombinePage::new();
        let (_, added) = closed.add_paths(vec![PathBuf::from("/local/full.pdf")], &strings);
        let mut page = CombinePage::new();
        page.add_paths(vec![PathBuf::from("/local/full.pdf")], &strings);
        let late = added.into_iter().map(|(id, _)| (id, Some(0))).collect();
        assert_eq!(page.set_sizes(late, 0, &strings), 0);
        assert_eq!(page.file_names(), ["full.pdf"]);
        assert_eq!(page.files[0].size, None);
    }

    #[gpui::test]
    fn combine_reads_sizes_after_the_rows_appear(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("combine-sizes", cx);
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

    /// A share that wakes too late, or one that refuses the question, says nothing of the file.
    #[gpui::test]
    fn combine_keeps_a_file_whose_drive_tells_no_size_in_time(cx: &mut gpui::TestAppContext) {
        use crate::store::reach::drills;
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("combine-slow-share", cx);
        cx.executor().allow_parking();
        let (slow, missing, away) = (
            dir.join("slow.pdf"),
            dir.join("missing.pdf"),
            dir.join("away").join("later.pdf"),
        );
        std::fs::write(&slow, b"%PDF-1.4\n").unwrap();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.document = None;
                viewer.status = crate::viewport::Status::Empty;
                viewer.open_combine_page(window, cx);
            });
        });
        let drive = drills::Dead::new(&slow);
        view.update(cx, |viewer, cx| {
            viewer.combine_add_paths(vec![slow.clone(), missing.clone(), away.clone()], cx);
        });
        cx.run_until_parked();
        drive.answer();
        drills::next_start(&slow);
        view.read_with(cx, |viewer, _| {
            let page = viewer.controls.combine_page.as_ref().unwrap();
            assert_eq!(
                page.file_names(),
                ["slow.pdf", "later.pdf"],
                "only the proven missing one in an existing folder is gone"
            );
            assert_eq!(page.files[0].size, None);
            assert_eq!(page.files[1].size, None);
            assert!(page.notice.is_some());
        });
        std::fs::remove_dir_all(dir).unwrap();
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
                viewer.combine_event(
                    Ran::Done(Box::new(Err(Some(Error::new("input", input.display()))))),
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
                    ("input", format!("huge.png\n{huge}"), "huge.png: "),
                ] {
                    viewer.combine_event(
                        Ran::Done(Box::new(Err(Some(Error::new(code, message))))),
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
                key: "updates.restartHeldDescription",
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
            page.running = Some((stop.clone(), Progress::new(2)));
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
            page.running = Some((run.clone(), Progress::new(2)));
            viewer.controls.combine_page = Some(page);
            let (reporter, events) = combine_progress::reports(cx.background_executor().clone());
            viewer.follow_combine(run, events, cx);
            reporter
        });
        let made = root.join("made.pdf");
        std::fs::write(&made, crate::whiteboard::build_blank_pdf(1)).unwrap();
        let name = PathBuf::from("combined.pdf");
        let edits = PilotEdit::generated_in(&store, name.clone(), &made).unwrap();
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
        reporter.done(Box::new(Ok(CombinedResult {
            edits,
            name,
            pages: 1,
            losses: Vec::new(),
        })));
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
                page.running = Some((stop.clone(), Progress::new(1)));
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
        for code in ["input", "online-only"] {
            let (line, _, file) = combine_failure_notice(&Error::new(code, name), &strings);
            assert_eq!(file.as_deref(), Some(name));
            assert!(line.contains(name));
            assert!(!line.contains(strings.text("errors.disk.full")));
        }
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
}
