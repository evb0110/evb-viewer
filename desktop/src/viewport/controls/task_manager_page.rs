//! Task Manager tab-like page (`Help > Task Manager` and More tools search).
//!
//! Drawing the page asks for the next sample, once a second and off the UI thread. A closed page,
//! a hidden tab or a window that draws no frames therefore samples nothing.

use super::{Viewer, settings_page};
use crate::ui::{ControlStates as _, Held};
use crate::{
    assistant, jobs,
    ledger::{host_available_memory, host_memory},
    shell::{
        catalog::Strings,
        commands::Action,
        settings::{PerformanceMode, Settings},
        theme::{KeyboardControl, Theme},
    },
    task_manager::{
        self, CacheSummary, EndAction, ProcessKind, ReportContext, RowDescriptor, RowSample,
        Sampler, Snapshot, SortColumn, SortState,
    },
    ui::{self, Kept, ProgressBar, TooltipExt as _, tokens},
    workspace::session,
};
use gpui::{
    AnyElement, App, ClickEvent, ClipboardItem, Context, FontWeight, KeyDownEvent, Role,
    ScrollHandle, SharedString, Window, div, prelude::*, px, rgba, svg,
};
use std::{
    collections::{BTreeMap, HashSet},
    path::PathBuf,
    time::{Duration, Instant},
};

const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
const NOTICE_LIFETIME: Duration = Duration::from_secs(4);
const PAGE_MAX_WIDTH: f32 = 1040.0;
const NARROW_LAYOUT_WIDTH: f32 = 640.0;

#[derive(Default)]
pub(super) struct TaskManagerPage {
    scroll: ScrollHandle,
    /// The last sample's processor times, taken by the sample that runs.
    sampler: Sampler,
    /// Background-sampled snapshot; keeps the previous sample painted while the next ticks.
    snapshot: Kept<u64, Snapshot>,
    next_sample_key: u64,
    report_context: ReportContext,
    sort: SortState,
    pointer_over_table: bool,
    selected_row: Option<String>,
    /// The process of the page reader that a Restart replaces.
    restarting: Option<u32>,
    notice: Option<(String, Instant)>,
    #[cfg(test)]
    sample_ticks: usize,
}

impl TaskManagerPage {
    fn current_notice(&self) -> Option<&str> {
        let (msg, at) = self.notice.as_ref()?;
        (at.elapsed() < NOTICE_LIFETIME).then_some(msg.as_str())
    }
}

fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

fn fill_placeholders(template: &str, pairs: &[(&str, String)]) -> String {
    let mut out = template.to_owned();
    for (name, val) in pairs {
        out = out.replace(&format!("{{{name}}}"), val);
    }
    out
}

const MEMORY_TOOLTIP: &str = if cfg!(target_os = "macos") {
    "taskManager.memoryTooltipMac"
} else if cfg!(windows) {
    "taskManager.memoryTooltipWindows"
} else {
    "taskManager.memoryTooltipLinuxPss"
};

fn processor_tooltip(logical_cpus: usize, strings: &Strings) -> String {
    fill_placeholders(
        strings.text("taskManager.processorTooltip"),
        &[("cores", logical_cpus.max(1).to_string())],
    )
}

fn performance_mode_label(mode: PerformanceMode, strings: &Strings) -> String {
    let key = match mode {
        PerformanceMode::Auto => "settings.performanceModeAuto",
        PerformanceMode::Low => "settings.performanceModeLow",
        PerformanceMode::Medium => "settings.performanceModeMedium",
        PerformanceMode::High => "settings.performanceModeHigh",
    };
    strings.text(key).to_owned()
}

fn row_icon(kind: ProcessKind) -> &'static str {
    match kind {
        ProcessKind::App => "ph:browsers",
        ProcessKind::PageReader => "ph:file-pdf",
        ProcessKind::OcrJob => "ph:text-aa",
        ProcessKind::ScanCleanupJob => "ph:scan",
        ProcessKind::OptimizeJob => "ph:sliders-horizontal",
        ProcessKind::ExportJob => "ph:export",
        ProcessKind::CombineJob => "ph:stack",
        ProcessKind::DocumentReadJob => "ph:file-pdf",
        ProcessKind::AssistantProgram => "ph:sparkle",
        ProcessKind::AssistantServer => "ph:wrench",
    }
}

/// The row, its title and whether `End` may stop it.
fn classify_job(kind: &str) -> (ProcessKind, &'static str, bool) {
    match kind {
        "ocr" | "ocr-pages" | "ocr-write" => (ProcessKind::OcrJob, "taskManager.jobOcr", true),
        "scan-detect" | "scan-convert" => (
            ProcessKind::ScanCleanupJob,
            "taskManager.jobScanCleanup",
            true,
        ),
        "optimize" => (ProcessKind::OptimizeJob, "taskManager.jobOptimize", true),
        // The last one makes an exported PDF smaller.
        "image-export" | "djvu-to-pdf" | "pdf-structure" => {
            (ProcessKind::ExportJob, "taskManager.jobExport", true)
        }
        "images-to-pdf" => (ProcessKind::CombineJob, "taskManager.jobCombine", true),
        // Reads the annotations of an opened document: editing waits for them.
        _ => (
            ProcessKind::DocumentReadJob,
            "taskManager.jobReading",
            false,
        ),
    }
}

fn all_workspaces(cx: &App) -> Vec<crate::workspace::window::WorkspaceHandle> {
    if cx.has_global::<session::Session>() {
        session::workspaces(cx)
    } else {
        Vec::new()
    }
}

/// What the sampler needs from the UI thread, and the paths of the open files.
///
/// Call it outside `update_window`: it reads every window's `Workspace`.
fn collect_sampling_inputs(
    cx: &App,
    self_viewer: Option<(gpui::EntityId, Option<crate::viewport::TaskManagerDocInfo>)>,
) -> (
    Vec<RowDescriptor>,
    CacheSummary,
    ReportContext,
    Vec<PathBuf>,
) {
    let settings = &cx.global::<Settings>().active;
    let strings = &settings.strings;
    let workspaces = all_workspaces(cx);
    let window_count = workspaces.len().max(1);

    // Deduplicate open documents by `document_key` (linked views share one Reader process).
    struct AggDoc {
        doc: crate::viewport::TaskManagerDocInfo,
        view_count: usize,
    }
    let mut docs_by_key: BTreeMap<u64, AggDoc> = BTreeMap::new();
    let mut total_page_cpu = 0u64;
    let mut total_thumb_cpu = 0u64;
    let mut total_preview_ram = 0u64;
    let mut total_preview_ram_cap = 0u64;
    let mut total_preview_disk = 0u64;

    for ws_handle in &workspaces {
        let Ok(ws) = ws_handle.read(cx) else { continue };
        let (_, tabs) = ws.agent_tabs();
        for (_, _, _, viewer) in tabs {
            let info = match &self_viewer {
                Some((id, info)) if viewer.entity_id() == *id => info.clone(),
                _ => viewer.read(cx).task_manager_doc_info(cx),
            };
            let Some(info) = info else {
                continue;
            };
            total_page_cpu = total_page_cpu.saturating_add(info.tile_breakdown.page_cpu_bytes);
            total_thumb_cpu =
                total_thumb_cpu.saturating_add(info.tile_breakdown.thumbnail_cpu_bytes);
            total_preview_ram = total_preview_ram.saturating_add(info.preview_memory_bytes);
            total_preview_ram_cap += crate::preview_cache::MAX_IN_MEMORY_BYTES as u64;

            docs_by_key
                .entry(info.document_key)
                .and_modify(|agg| {
                    agg.view_count += 1;
                    agg.doc.mutating |= info.mutating;
                    agg.doc.reader_active_requests = agg
                        .doc
                        .reader_active_requests
                        .max(info.reader_active_requests);
                    if agg.doc.reader_pid.is_none() {
                        agg.doc.reader_pid = info.reader_pid;
                    }
                })
                .or_insert_with(|| {
                    total_preview_disk = total_preview_disk.saturating_add(info.preview_disk_bytes);
                    AggDoc {
                        doc: info,
                        view_count: 1,
                    }
                });
        }
    }

    let open_doc_count = docs_by_key.len();
    let open_doc_pages: usize = docs_by_key.values().map(|a| a.doc.page_count).sum();
    let open_files = docs_by_key.values().map(|a| a.doc.path.clone()).collect();

    let mut descriptors = Vec::new();

    // 1. Main app row.
    let app_windows = if window_count == 1 {
        strings.text("taskManager.appWindowSingle").to_owned()
    } else {
        fill_placeholders(
            strings.text("taskManager.appWindows"),
            &[("count", window_count.to_string())],
        )
    };
    let app_activity = match open_doc_count {
        0 => strings.text("taskManager.idle").to_owned(),
        1 => strings.text("taskManager.openDocumentSingle").to_owned(),
        n => fill_placeholders(
            strings.text("taskManager.openDocumentsCount"),
            &[("count", n.to_string())],
        ),
    };
    descriptors.push(RowDescriptor {
        id: "app".into(),
        kind: ProcessKind::App,
        label: crate::version::product_name().to_owned(),
        subtitle: format!(
            "{} · {app_windows}",
            strings.text("taskManager.appSubtitle")
        ),
        document_name: None,
        root_pid: Some(std::process::id()),
        in_process: false,
        activity: app_activity,
        can_end: false,
        end_action: None,
    });

    // 2. Open document page readers (deduplicated per reader PID / document_key).
    let mut seen_reader_pids: HashSet<u32> = HashSet::new();
    for (&doc_key, agg) in &docs_by_key {
        let doc = &agg.doc;
        if let Some(pid) = doc.reader_pid
            && !seen_reader_pids.insert(pid)
        {
            continue;
        }
        let base_sub = if doc.is_djvu {
            strings.text("taskManager.pageReaderSubtitleDjvu")
        } else {
            strings.text("taskManager.pageReaderSubtitlePdf")
        };
        let subtitle = if agg.view_count > 1 {
            let views = fill_placeholders(
                strings.text("taskManager.pageReaderSplitViews"),
                &[("count", agg.view_count.to_string())],
            );
            format!("{base_sub} · {views}")
        } else {
            base_sub.to_owned()
        };
        let activity = if doc.reader_active_requests > 0 {
            fill_placeholders(
                strings.text("taskManager.pageReaderDrawing"),
                &[("page", doc.current_page.to_string())],
            )
        } else {
            fill_placeholders(
                strings.text("taskManager.pageReaderIdle"),
                &[
                    ("page", doc.current_page.to_string()),
                    ("total", doc.page_count.max(1).to_string()),
                ],
            )
        };
        descriptors.push(RowDescriptor {
            id: format!("reader:{doc_key}"),
            kind: ProcessKind::PageReader,
            label: "Page reader".into(),
            subtitle,
            document_name: Some(doc.name.clone()),
            root_pid: doc.reader_pid,
            in_process: false,
            activity,
            can_end: !doc.mutating && doc.reader_pid.is_some(),
            end_action: Some(EndAction::RestartReader {
                document_key: doc_key,
            }),
        });
    }

    // 3. Active background jobs.
    if let Some(supervisor) = jobs::existing_app() {
        for job in supervisor.active_jobs() {
            let (kind, title_key, cancellable) = classify_job(&job.kind);
            let doc_name = job.display_name.clone().or_else(|| {
                job.input
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
            });
            let activity = match job.phase {
                jobs::Phase::Queued => strings.text("taskManager.jobQueued").to_owned(),
                jobs::Phase::Stopping => strings.text("taskManager.jobStopping").to_owned(),
                jobs::Phase::Running | jobs::Phase::Ended => match job.progress {
                    Some((done, total)) if total > 0 => {
                        let pct = ((u64::from(done) * 100) / u64::from(total)).min(100);
                        let steps = fill_placeholders(
                            strings.text("taskManager.jobProgress"),
                            &[
                                ("completed", done.to_string()),
                                ("total", total.to_string()),
                                ("percent", pct.to_string()),
                            ],
                        );
                        jobs::eta::with_time(steps, job.left, strings)
                    }
                    _ => strings.text("taskManager.jobRunning").to_owned(),
                },
            };
            descriptors.push(RowDescriptor {
                id: format!("job:{}", job.id),
                kind,
                label: strings.text(title_key).to_owned(),
                subtitle: strings.text("taskManager.jobSubtitle").to_owned(),
                document_name: doc_name,
                root_pid: job.engine_pid,
                in_process: false,
                activity,
                can_end: cancellable && job.phase != jobs::Phase::Stopping,
                end_action: cancellable.then_some(EndAction::CancelJob { job_id: job.id }),
            });
        }
    }

    // 4. Assistant programs & servers (server rows appear only when running; no End on servers).
    let assistant_info = assistant::runtime::task_manager_info(cx);
    for prog in assistant_info.programs {
        let activity = match &prog.status {
            assistant::chat::Status::Starting => {
                strings.text("taskManager.assistantStarting").to_owned()
            }
            assistant::chat::Status::Streaming => match &prog.tool {
                Some(tool) => fill_placeholders(
                    strings.text("taskManager.assistantRunningTool"),
                    &[("tool", tool.clone())],
                ),
                None => strings.text("taskManager.assistantStreaming").to_owned(),
            },
            assistant::chat::Status::Stopping => {
                strings.text("taskManager.assistantStopping").to_owned()
            }
            assistant::chat::Status::Idle | assistant::chat::Status::Blocked(_) => {
                strings.text("taskManager.assistantReady").to_owned()
            }
        };
        let label = fill_placeholders(
            strings.text("taskManager.assistantProgram"),
            &[("provider", prog.driver_label.to_owned())],
        );
        descriptors.push(RowDescriptor {
            id: format!("assistant:{}:{}", prog.key.instance, prog.key.owner.tab),
            kind: ProcessKind::AssistantProgram,
            label,
            subtitle: strings
                .text("taskManager.assistantProgramSubtitle")
                .to_owned(),
            document_name: None,
            root_pid: Some(prog.pid),
            in_process: false,
            activity,
            can_end: true,
            end_action: Some(EndAction::StopAssistantProgram(prog.key)),
        });
    }
    let servers = [
        (
            "assistant-server:external",
            assistant_info.external_server,
            "taskManager.assistantServerExternal",
            "taskManager.assistantServerExternalSubtitle",
        ),
        (
            "assistant-server:embedded",
            assistant_info.embedded_server,
            "taskManager.assistantServerEmbedded",
            "taskManager.assistantServerEmbeddedSubtitle",
        ),
    ];
    for (id, server, label, subtitle) in servers {
        let Some(server) = server else { continue };
        let activity = if server.active_requests > 0 {
            strings.count(
                "taskManager.assistantServerHandling",
                server.active_requests,
            )
        } else {
            fill_placeholders(
                strings.text("taskManager.assistantServerListening"),
                &[("port", server.port.to_string())],
            )
        };
        descriptors.push(RowDescriptor {
            id: id.into(),
            kind: ProcessKind::AssistantServer,
            label: strings.text(label).to_owned(),
            subtitle: strings.text(subtitle).to_owned(),
            document_name: None,
            root_pid: None,
            in_process: true,
            activity,
            can_end: false,
            end_action: None,
        });
    }

    // 5. Internal caches, graphics memory, host RAM, and performance mode.
    let pool = crate::viewport::pool_snapshot(cx);
    let logical_cpus = std::thread::available_parallelism().map_or(1, usize::from);
    let caches = CacheSummary {
        page_tiles_cpu_bytes: total_page_cpu,
        page_tiles_cpu_budget_bytes: pool.policy.cpu_bytes,
        thumbnails_bytes: total_thumb_cpu,
        thumbnails_budget_bytes: pool.policy.cpu_bytes,
        previews_memory_bytes: total_preview_ram,
        previews_memory_budget_bytes: total_preview_ram_cap,
        previews_disk_bytes: total_preview_disk,
        gpu_bytes: pool.gpu_bytes,
        gpu_budget_bytes: pool.policy.gpu_bytes,
        gpu_peak_bytes: pool.gpu_peak_bytes,
        host_total_memory_bytes: host_memory(),
        host_available_memory_bytes: host_available_memory(),
        performance_mode: crate::ledger::resources::start_mode(),
        memory_tier: pool.tier,
        logical_cpus,
    };

    let report_ctx = ReportContext {
        app_name: crate::version::product_name().to_owned(),
        app_version: crate::version::APP_VERSION.to_owned(),
        app_commit: option_env!("EVB_BUILD_COMMIT")
            .unwrap_or("unknown")
            .to_owned(),
        screen_scale: 0.0,
        ui_scale: settings.scale(),
        gpu_device: None,
        gpu_driver: None,
        open_document_count: open_doc_count,
        open_document_pages: open_doc_pages,
    };

    (descriptors, caches, report_ctx, open_files)
}

impl Viewer {
    fn task_manager_page(&self) -> Option<&TaskManagerPage> {
        match &self.controls.tool {
            Some(super::Tool::TaskManager(page)) => Some(page),
            _ => None,
        }
    }

    fn task_manager_page_mut(&mut self) -> Option<&mut TaskManagerPage> {
        match &mut self.controls.tool {
            Some(super::Tool::TaskManager(page)) => Some(page),
            _ => None,
        }
    }

    pub(crate) fn is_task_manager_page(&self) -> bool {
        self.task_manager_page().is_some()
    }

    pub(crate) fn pause_task_manager_sampling(&mut self) {
        if let Some(page) = self.task_manager_page_mut() {
            page.snapshot.cancel_pending();
        }
    }

    pub(crate) fn open_task_manager_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        self.commit_inline_editors(window, cx);
        self.leave_combine_page();
        if !self.is_task_manager_page() {
            self.controls.tool = Some(super::Tool::TaskManager(TaskManagerPage::default()));
        }
        cx.notify();
    }

    pub(super) fn close_task_manager_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_task_manager_page() {
            self.controls.tool = None;
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    /// Asks for the next sample. Drawing the page calls it, so each sample needs a frame of the last.
    fn request_task_manager_sample(&mut self, cx: &mut Context<Self>) {
        let Some(super::Tool::TaskManager(page)) = &mut self.controls.tool else {
            return;
        };
        if !self.pane_visible || page.snapshot.is_waiting() {
            return;
        }
        let delay = page.snapshot.shown().is_some().then_some(SAMPLE_INTERVAL);
        page.next_sample_key = page.next_sample_key.wrapping_add(1);
        let key = page.next_sample_key;
        page.snapshot.load_staged(
            key,
            delay,
            None,
            cx,
            |viewer| viewer.task_manager_page_mut().map(|p| &mut p.snapshot),
            |viewer, _, cx| {
                let self_info = (cx.entity_id(), viewer.task_manager_doc_info(cx));
                let (descriptors, caches, report_context, files) =
                    collect_sampling_inputs(cx, Some(self_info));
                let Some(page) = viewer.task_manager_page_mut() else {
                    return crate::ui::kept::Stage::Cancel;
                };
                let sampler = std::mem::take(&mut page.sampler);
                crate::ui::kept::Stage::Read((sampler, descriptors, caches, report_context, files))
            },
            |(mut sampler, descriptors, caches, report_context, files)| {
                let snapshot = sampler.sample(descriptors, caches, &files);
                (sampler, report_context, snapshot)
            },
            |viewer, _, (sampler, report_context, snapshot), _| {
                let page = viewer.task_manager_page_mut()?;
                page.sampler = sampler;
                page.report_context = report_context;
                #[cfg(test)]
                {
                    page.sample_ticks += 1;
                }
                Some(snapshot)
            },
        );
    }

    pub(super) fn task_manager_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let m = event.keystroke.modifiers;
        if m.modified() {
            return false;
        }
        match key {
            "escape" => {
                self.close_task_manager_page(window, cx);
                true
            }
            "up" | "down" => {
                let Some(page) = self.task_manager_page_mut() else {
                    return false;
                };
                let Some(snapshot) = page.snapshot.shown() else {
                    return false;
                };
                let ordered = page.sort.ordered_indices(
                    &snapshot.rows,
                    Instant::now(),
                    page.pointer_over_table,
                );
                if ordered.is_empty() {
                    return false;
                }
                let current_pos = page.selected_row.as_deref().and_then(|sel| {
                    ordered
                        .iter()
                        .position(|&idx| snapshot.rows[idx].descriptor.id == sel)
                });
                let next_pos = match (key, current_pos) {
                    ("down", None) => 0,
                    ("down", Some(i)) => (i + 1).min(ordered.len() - 1),
                    ("up", None) => ordered.len() - 1,
                    ("up", Some(i)) => i.saturating_sub(1),
                    _ => 0,
                };
                page.selected_row = Some(snapshot.rows[ordered[next_pos]].descriptor.id.clone());
                cx.notify();
                true
            }
            _ => false,
        }
    }

    fn execute_end_action(&mut self, action: EndAction, cx: &mut Context<Self>) {
        match action {
            EndAction::RestartReader { document_key } => {
                // Deferred: this window's `Workspace` is borrowed until the click ends.
                let page = cx.entity();
                cx.defer(move |cx| {
                    // Views of one document share the reader, so the first one is enough.
                    let shown = all_workspaces(cx).into_iter().find_map(|workspace| {
                        let tabs = workspace.read(cx).ok()?.agent_tabs().1;
                        tabs.into_iter()
                            .map(|(_, _, _, viewer)| viewer.read(cx))
                            .find(|viewer| {
                                viewer.task_manager_doc_info(cx).is_some_and(|info| {
                                    info.document_key == document_key && !info.mutating
                                })
                            })
                    });
                    if let Some(viewer) = shown {
                        viewer.restart_page_reader();
                        let pid = viewer.document.as_ref().and_then(|doc| doc.reader.pid());
                        page.update(cx, |viewer, cx| {
                            if let Some(page) = viewer.task_manager_page_mut() {
                                page.restarting = pid;
                                cx.notify();
                            }
                        });
                    }
                });
            }
            EndAction::CancelJob { job_id } => {
                if let Some(supervisor) = jobs::existing_app() {
                    supervisor.cancel(job_id);
                }
            }
            EndAction::StopAssistantProgram(key) => {
                assistant::runtime::stop_provider(&key, cx);
            }
        }
        cx.notify();
    }

    fn free_all_rebuildable_memory(&mut self, cx: &mut Context<Self>) {
        // Defer out of `Window::update` so `cx.windows()` includes the active window.
        cx.spawn(async move |this, cx| {
            let freed = cx.update(session::release_memory_manual);
            let _ = this.update(cx, |viewer, cx| {
                let strings = cx.global::<Settings>().active.strings.clone();
                let msg = if freed > 0 {
                    fill_placeholders(
                        strings.text("taskManager.freedMemory"),
                        &[("amount", strings.format_bytes(freed))],
                    )
                } else {
                    strings.text("taskManager.nothingToFree").to_owned()
                };
                if let Some(page) = viewer.task_manager_page_mut() {
                    page.notice = Some((msg, Instant::now()));
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn copy_task_manager_report(&mut self, window: &Window, cx: &mut Context<Self>) {
        let strings = cx.global::<Settings>().active.strings.clone();
        let Some(page) = self.task_manager_page_mut() else {
            return;
        };
        let Some(snapshot) = page.snapshot.shown() else {
            return;
        };
        let mut ctx = page.report_context.clone();
        ctx.screen_scale = window.scale_factor();
        (ctx.gpu_device, ctx.gpu_driver) = task_manager::gpu_info(window);
        let report = task_manager::format_report(snapshot, &ctx, |b| strings.format_bytes(b));
        cx.write_to_clipboard(ClipboardItem::new_string(report));
        page.notice = Some((
            strings.text("taskManager.reportCopied").to_owned(),
            Instant::now(),
        ));
        cx.notify();
    }

    pub(super) fn task_manager_page_element(
        &mut self,
        theme: Theme,
        scale: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.request_task_manager_sample(cx);
        let dark = cx.global::<Settings>().active.dark;
        let strings = cx.global::<Settings>().active.strings.clone();
        let pane_width = self.effective_pane_width(window);
        let narrow = pane_width < NARROW_LAYOUT_WIDTH * scale;
        let s = |v: f32| px(v * scale);
        let display_font = ui::display_font(cx);

        let now = Instant::now();
        let (
            snapshot_opt,
            ordered_indices,
            sort_col,
            sort_desc,
            pointer_over_table,
            selected_row,
            restarting,
            notice,
            scroll_handle,
            measured,
        ) = {
            let page = self
                .task_manager_page_mut()
                .expect("task_manager_page present");
            let ordered = page
                .snapshot
                .shown()
                .map(|snap| {
                    page.sort
                        .ordered_indices(&snap.rows, now, page.pointer_over_table)
                })
                .unwrap_or_default();
            (
                page.snapshot.shown().cloned(),
                ordered,
                page.sort.column,
                page.sort.descending,
                page.pointer_over_table,
                page.selected_row.clone(),
                page.restarting,
                page.current_notice().map(str::to_owned),
                page.scroll.clone(),
                page.snapshot.shown().is_some() || page.snapshot.waiting_shown(),
            )
        };

        let logical_cpus = snapshot_opt.as_ref().map_or_else(
            || std::thread::available_parallelism().map_or(1, usize::from),
            |snap| snap.caches.logical_cpus,
        );
        let mem_tip = strings.text(MEMORY_TOOLTIP).to_owned();
        let cpu_tip = processor_tooltip(logical_cpus, &strings);

        // Header: display title + Free memory + Copy report (two buttons only; no subtitle).
        let free_label = text(cx, "taskManager.freeMemory");
        let copy_label = text(cx, "taskManager.copyReport");
        let palette = crate::ui::contrast::palette(dark);
        let primary_fg: gpui::Hsla = rgba(palette.primary_fg).into();
        let primary_hover: gpui::Hsla = rgba(palette.primary_hover).into();

        let free_btn = div()
            .id("tm-free-memory")
            .debug_selector(|| "tm-free-memory".into())
            .role(Role::Button)
            .aria_label(free_label.clone())
            .keyboard_control(theme)
            .h(s(32.0))
            .px(s(12.0))
            .rounded(s(tokens::RADIUS))
            .border_1()
            .border_color(theme.strong_border)
            .bg(theme.chrome)
            .text_color(theme.text)
            .text_size(s(tokens::FONT_SIZE_XS))
            .font_weight(FontWeight::MEDIUM)
            .flex()
            .items_center()
            .gap(s(6.0))
            .control_states(theme.raised, false)
            .child(svg().path("ph:trash").size(s(14.0)).text_color(theme.muted))
            .child(free_label)
            .on_click(cx.listener(|viewer, _, _, cx| {
                viewer.free_all_rebuildable_memory(cx);
            }));

        let copy_btn = div()
            .id("tm-copy-report")
            .debug_selector(|| "tm-copy-report".into())
            .role(Role::Button)
            .aria_label(copy_label.clone())
            .keyboard_control(theme)
            .h(s(32.0))
            .px(s(12.0))
            .rounded(s(tokens::RADIUS))
            .border_1()
            .border_color(theme.primary)
            .bg(theme.primary)
            .text_color(primary_fg)
            .text_size(s(tokens::FONT_SIZE_XS))
            .font_weight(FontWeight::MEDIUM)
            .flex()
            .items_center()
            .gap(s(6.0))
            .hover(move |st| st.bg(primary_hover).border_color(primary_hover))
            .child(svg().path("ph:copy").size(s(14.0)).text_color(primary_fg))
            .child(copy_label)
            .on_click(cx.listener(|viewer, _, window, cx| {
                viewer.copy_task_manager_report(window, cx);
            }));

        let mut header = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(s(12.0))
            .pb(s(14.0))
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .font_family(display_font)
                    .text_size(s(22.0))
                    .text_color(theme.strong)
                    .child(text(cx, "taskManager.title")),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(s(8.0))
                    .when_some(notice, |el, msg| {
                        el.child(
                            div()
                                .id("tm-status-notice")
                                .text_size(s(tokens::FONT_SIZE_XS))
                                .text_color(theme.muted)
                                .pr(s(4.0))
                                .child(msg),
                        )
                    })
                    .child(free_btn)
                    .child(copy_btn),
            );
        header = header.w_full();

        // Fixed numeric + action column widths so live values never shift layout.
        let mem_col_w = s(if narrow { 90.0 } else { 112.0 });
        let cpu_col_w = s(if narrow { 82.0 } else { 104.0 });
        let act_col_w = s(168.0);
        let end_col_w = s(if narrow { 78.0 } else { 96.0 });

        let sort_caret = |col: SortColumn| -> Option<&'static str> {
            (sort_col == col).then_some(if sort_desc {
                "ph:caret-down"
            } else {
                "ph:caret-up"
            })
        };

        let make_sort_btn = |id: &'static str,
                             label: String,
                             col: SortColumn,
                             align_right: bool,
                             cx: &mut Context<Self>| {
            let caret = sort_caret(col);
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label.clone())
                .keyboard_control(theme)
                .flex()
                .items_center()
                .when(align_right, |el| el.justify_end())
                .gap(s(4.0))
                .rounded(s(3.0))
                .px(s(2.0))
                .hover(move |st| st.text_color(theme.strong))
                .child(label)
                .when_some(caret, |el, icon| {
                    el.child(svg().path(icon).size(s(11.0)).text_color(theme.primary))
                })
                .on_click(cx.listener(move |viewer, _, _, cx| {
                    if let Some(page) = viewer.task_manager_page_mut()
                        && let Some(snap) = page.snapshot.shown()
                    {
                        page.sort.toggle_column(col, Instant::now(), &snap.rows);
                        cx.notify();
                    }
                }))
        };

        let mem_info_btn = ui::IconButton::new(
            "tm-memory-info",
            "ph:info",
            SharedString::from(strings.text("taskManager.memoryInfoLabel").to_owned()),
        )
        .size(s(18.0))
        .icon_size(s(12.0))
        .tooltip_text(SharedString::from(mem_tip));

        let cpu_info_btn = ui::IconButton::new(
            "tm-processor-info",
            "ph:info",
            SharedString::from(strings.text("taskManager.processorInfoLabel").to_owned()),
        )
        .size(s(18.0))
        .icon_size(s(12.0))
        .tooltip_text(SharedString::from(cpu_tip));

        let table_header = div()
            .w_full()
            .flex()
            .items_center()
            .px(s(12.0))
            .py(s(7.0))
            .bg(theme.elevated)
            .border_b_1()
            .border_color(theme.border)
            .text_size(s(tokens::FONT_SIZE_XS))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.muted)
            .child(div().flex_1().min_w(px(0.)).child(make_sort_btn(
                "tm-sort-task",
                text(cx, "taskManager.columnTask"),
                SortColumn::Name,
                false,
                cx,
            )))
            .child(
                div()
                    .w(mem_col_w)
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(s(2.0))
                    .child(make_sort_btn(
                        "tm-sort-memory",
                        text(cx, "taskManager.columnMemory"),
                        SortColumn::Memory,
                        true,
                        cx,
                    ))
                    .child(mem_info_btn),
            )
            .child(
                div()
                    .w(cpu_col_w)
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(s(2.0))
                    .child(make_sort_btn(
                        "tm-sort-cpu",
                        text(cx, "taskManager.columnProcessor"),
                        SortColumn::Cpu,
                        true,
                        cx,
                    ))
                    .child(cpu_info_btn),
            )
            .when(!narrow, |el| {
                el.child(
                    div()
                        .w(act_col_w)
                        .flex_shrink_0()
                        .pl(s(12.0))
                        .child(make_sort_btn(
                            "tm-sort-activity",
                            text(cx, "taskManager.columnActivity"),
                            SortColumn::Activity,
                            false,
                            cx,
                        )),
                )
            })
            .child(
                div()
                    .w(end_col_w)
                    .flex_shrink_0()
                    .flex()
                    .justify_end()
                    .text_color(theme.dimmed)
                    .child(""),
            );

        // Table rows.
        let mut rows_el = div()
            .id("tm-table-body")
            .role(Role::List)
            .aria_label(text(cx, "taskManager.sectionTasks"))
            .w_full()
            .flex()
            .flex_col()
            .on_hover(cx.listener(|viewer, hovered: &bool, _, cx| {
                if let Some(page) = viewer.task_manager_page_mut()
                    && page.pointer_over_table != *hovered
                {
                    page.pointer_over_table = *hovered;
                    cx.notify();
                }
            }));

        if let Some(snapshot) = snapshot_opt.as_ref() {
            let is_job = |index: usize| snapshot.rows[index].descriptor.kind.is_readers_job();
            for (display_idx, &row_idx) in ordered_indices.iter().enumerate() {
                let row: &RowSample = &snapshot.rows[row_idx];
                if display_idx > 0 && is_job(ordered_indices[display_idx - 1]) && !is_job(row_idx) {
                    rows_el = rows_el.child(
                        div()
                            .px(s(12.0))
                            .py(s(6.0))
                            .bg(theme.elevated)
                            .text_size(s(tokens::FONT_SIZE_XS))
                            .text_color(theme.muted)
                            .child(text(cx, "taskManager.appProcesses")),
                    );
                }
                let row_id = row.descriptor.id.clone();
                let is_selected = selected_row.as_deref() == Some(row_id.as_str());
                // The next sample finds another process.
                let restarts = restarting.is_some() && row.descriptor.root_pid == restarting;
                let activity = if restarts {
                    text(cx, "taskManager.pageReaderRestarting")
                } else {
                    row.descriptor.activity.clone()
                };
                let icon = row_icon(row.descriptor.kind);

                let mem_text = if row.descriptor.in_process {
                    strings.text("taskManager.inTheApp").to_owned()
                } else {
                    row.memory_bytes
                        .map(|b| strings.format_bytes(b))
                        .unwrap_or_else(|| "-".into())
                };
                let cpu_text = if row.descriptor.in_process {
                    strings.text("taskManager.inTheApp").to_owned()
                } else {
                    row.cpu_percent
                        .map(|v| strings.format_percent_fixed(v, 1))
                        .unwrap_or_else(|| "-".into())
                };
                let numeric_muted = row.descriptor.in_process || row.memory_bytes.is_none();
                let cpu_muted = row.descriptor.in_process || row.cpu_percent.is_none();

                let action_btn: Option<AnyElement> =
                    row.descriptor.end_action.clone().map(|end_action| {
                        let is_restart = row.descriptor.kind == ProcessKind::PageReader;
                        let btn_label = if is_restart {
                            strings.text("taskManager.restart").to_owned()
                        } else {
                            strings.text("taskManager.end").to_owned()
                        };
                        let enabled = row.descriptor.can_end;
                        let held = if restarts { Held::Open } else { Held::Off };
                        let tip = if is_restart {
                            if enabled {
                                strings.text("taskManager.restartTooltip").to_owned()
                            } else {
                                strings.text("taskManager.restartBusyTooltip").to_owned()
                            }
                        } else {
                            strings.text("taskManager.endTooltip").to_owned()
                        };
                        let btn_id = SharedString::from(format!("tm-end-{row_id}"));
                        let danger_bg = theme.error.opacity(if dark { 0.16 } else { 0.08 });
                        let el = div()
                            .id(btn_id.clone())
                            .debug_selector(move || btn_id.to_string())
                            .role(Role::Button)
                            .aria_label(format!("{btn_label}: {}", row.descriptor.title()))
                            .when(enabled, |b| b.keyboard_control(theme))
                            .h(s(26.0))
                            .px(s(10.0))
                            .rounded(s(4.0))
                            .border_1()
                            .border_color(if enabled {
                                theme.strong_border
                            } else {
                                theme.border
                            })
                            .text_size(s(tokens::FONT_SIZE_XS))
                            .text_color(if enabled { theme.text } else { theme.dimmed })
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(enabled, |b| {
                                if is_restart {
                                    b.control_states(theme.row, held)
                                } else {
                                    b.hover(move |st| {
                                        st.bg(danger_bg)
                                            .border_color(theme.error)
                                            .text_color(theme.error)
                                    })
                                }
                            })
                            .child(btn_label)
                            .app_tooltip(SharedString::from(tip), "");
                        if enabled {
                            el.on_click(cx.listener(move |viewer, event: &ClickEvent, _, cx| {
                                if crate::ui::icon_button::first_click(event.click_count())
                                    && !restarts
                                {
                                    viewer.execute_end_action(end_action.clone(), cx);
                                }
                            }))
                            .into_any_element()
                        } else {
                            el.into_any_element()
                        }
                    });

                let row_el_id = SharedString::from(format!("tm-row-{row_id}"));
                let select_id = row_id;
                let subtitle_line = if narrow && !activity.is_empty() {
                    if row.descriptor.subtitle.is_empty() {
                        activity.clone()
                    } else {
                        format!("{} · {}", row.descriptor.subtitle, activity)
                    }
                } else {
                    row.descriptor.subtitle.clone()
                };

                let row_view = div()
                    .id(row_el_id)
                    .role(Role::ListItem)
                    .aria_label(format!(
                        "{}, {}: {mem_text}, {}: {cpu_text}",
                        row.descriptor.title(),
                        strings.text("taskManager.columnMemory"),
                        strings.text("taskManager.columnProcessor"),
                    ))
                    .aria_description(subtitle_line.clone())
                    .aria_selected(is_selected)
                    // Up and Down move the mark while the page keeps the keyboard.
                    .when(is_selected, |el| el.aria_active_descendant())
                    .w_full()
                    .flex()
                    .items_center()
                    .px(s(12.0))
                    .py(s(8.0))
                    .when(display_idx > 0, |el| {
                        el.border_t_1().border_color(theme.border)
                    })
                    .control_states(theme.raised, is_selected)
                    .on_click(cx.listener(move |viewer, _, _, cx| {
                        if let Some(page) = viewer.task_manager_page_mut() {
                            page.selected_row = Some(select_id.clone());
                            cx.notify();
                        }
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .items_center()
                            .gap(s(9.0))
                            .child(
                                svg()
                                    .path(icon)
                                    .size(s(16.0))
                                    .flex_shrink_0()
                                    .text_color(theme.primary),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_size(s(tokens::FONT_SIZE_SM - 1.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.strong)
                                            .truncate()
                                            .child(row.descriptor.title()),
                                    )
                                    .when(!subtitle_line.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .text_size(s(tokens::FONT_SIZE_XS - 0.5))
                                                .text_color(theme.muted)
                                                .truncate()
                                                .child(subtitle_line),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .w(mem_col_w)
                            .flex_shrink_0()
                            .flex()
                            .justify_end()
                            .text_size(s(tokens::FONT_SIZE_XS))
                            .when(!row.descriptor.in_process, |el| {
                                el.font_family(tokens::FONT_MONO[0])
                            })
                            .text_color(if numeric_muted {
                                theme.dimmed
                            } else {
                                theme.strong
                            })
                            .child(mem_text),
                    )
                    .child(
                        div()
                            .w(cpu_col_w)
                            .flex_shrink_0()
                            .flex()
                            .justify_end()
                            .text_size(s(tokens::FONT_SIZE_XS))
                            .when(!row.descriptor.in_process, |el| {
                                el.font_family(tokens::FONT_MONO[0])
                            })
                            .text_color(if cpu_muted {
                                theme.dimmed
                            } else {
                                theme.strong
                            })
                            .child(cpu_text),
                    )
                    .when(!narrow, |el| {
                        el.child(
                            div()
                                .w(act_col_w)
                                .flex_shrink_0()
                                .pl(s(12.0))
                                .text_size(s(tokens::FONT_SIZE_XS))
                                .text_color(theme.muted)
                                .line_clamp(2)
                                .child(activity),
                        )
                    })
                    .child(
                        div()
                            .w(end_col_w)
                            .flex_shrink_0()
                            .flex()
                            .justify_end()
                            .when_some(action_btn, |el, btn| el.child(btn)),
                    );
                rows_el = rows_el.child(row_view);
            }
        }

        // Pinned Total footer row.
        let total_mem_text = snapshot_opt
            .as_ref()
            .map(|snap| strings.format_bytes(snap.total_memory_bytes))
            .unwrap_or_else(|| "-".into());
        let total_cpu_text = snapshot_opt
            .as_ref()
            .and_then(|snap| snap.total_cpu_percent)
            .map(|v| strings.format_percent_fixed(v, 1))
            .unwrap_or_else(|| "-".into());
        let total_proc_text = snapshot_opt
            .as_ref()
            .map(|snap| strings.count("taskManager.processCount", snap.total_process_count))
            .unwrap_or_default();

        let table_footer = div()
            .id("tm-total-row")
            .w_full()
            .flex()
            .items_center()
            .px(s(12.0))
            .py(s(9.0))
            .bg(theme.elevated)
            .border_t_1()
            .border_color(theme.strong_border)
            .text_size(s(tokens::FONT_SIZE_XS))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.strong)
            .child(div().flex_1().child(text(cx, "taskManager.total")))
            .child(
                div()
                    .w(mem_col_w)
                    .flex_shrink_0()
                    .flex()
                    .justify_end()
                    .font_family(tokens::FONT_MONO[0])
                    .child(total_mem_text),
            )
            .child(
                div()
                    .w(cpu_col_w)
                    .flex_shrink_0()
                    .flex()
                    .justify_end()
                    .font_family(tokens::FONT_MONO[0])
                    .child(total_cpu_text),
            )
            .when(!narrow, |el| {
                el.child(
                    div()
                        .w(act_col_w)
                        .flex_shrink_0()
                        .pl(s(12.0))
                        .font_weight(FontWeight::NORMAL)
                        .text_color(theme.muted)
                        .child(total_proc_text),
                )
            })
            .child(div().w(end_col_w).flex_shrink_0());

        let show_pause_hint =
            pointer_over_table && matches!(sort_col, SortColumn::Memory | SortColumn::Cpu);
        let section_header = div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .mt(s(16.0))
            .mb(s(8.0))
            .child(
                div()
                    .text_size(s(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.dimmed)
                    .child(text(cx, "taskManager.sectionTasks").to_uppercase()),
            )
            .when(show_pause_hint, |el| {
                el.child(
                    div()
                        .text_size(s(11.5))
                        .text_color(theme.muted)
                        .child(text(cx, "taskManager.sortPausedHint")),
                )
            });

        let table_card = div()
            .debug_selector(|| "tm-table".into())
            .w_full()
            .rounded(s(tokens::RADIUS))
            .border_1()
            .border_color(theme.border)
            .bg(theme.chrome)
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(table_header)
            .child(rows_el)
            .child(table_footer);

        // Section 2: Caches & graphics memory + Computer memory & performance mode.
        let caches = snapshot_opt
            .as_ref()
            .map(|snap| snap.caches.clone())
            .unwrap_or_default();

        let meter_row = |id: &'static str, label: String, used: u64, allowed: u64| {
            let ratio = if allowed > 0 {
                (used as f64 / allowed as f64).clamp(0.0, 1.0) as f32
            } else {
                0.0
            };
            let used_s = strings.format_bytes(used);
            let allowed_s = strings.format_bytes(allowed);
            div()
                .flex()
                .flex_col()
                .gap(s(4.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(s(8.0))
                        .text_size(s(tokens::FONT_SIZE_XS))
                        .child(div().text_color(theme.text).child(label.clone()))
                        .child(
                            div()
                                .font_family(tokens::FONT_MONO[0])
                                .text_color(theme.muted)
                                .child(format!("{used_s} / {allowed_s}")),
                        ),
                )
                .child(ProgressBar::new(id, SharedString::from(label)).value(Some(ratio)))
        };

        let caches_card = div()
            .flex_1()
            .min_w(px(0.))
            .rounded(s(tokens::RADIUS))
            .border_1()
            .border_color(theme.border)
            .bg(theme.chrome)
            .p(s(14.0))
            .flex()
            .flex_col()
            .gap(s(10.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .justify_between()
                    .gap_x(s(8.0))
                    .child(
                        div()
                            .text_size(s(tokens::FONT_SIZE_XS))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.strong)
                            .child(text(cx, "taskManager.sectionCaches")),
                    )
                    .child(
                        div()
                            .text_size(s(11.0))
                            .text_color(theme.muted)
                            .child(text(cx, "taskManager.usedAllowed")),
                    ),
            )
            .child(meter_row(
                "tm-cache-pages",
                text(cx, "taskManager.cachePagePictures"),
                caches.page_tiles_cpu_bytes,
                caches.page_tiles_cpu_budget_bytes,
            ))
            .child(meter_row(
                "tm-cache-thumbnails",
                text(cx, "taskManager.cacheThumbnails"),
                caches.thumbnails_bytes,
                caches.thumbnails_budget_bytes,
            ))
            .child(meter_row(
                "tm-cache-previews",
                text(cx, "taskManager.cachePreviews"),
                caches.previews_memory_bytes,
                caches.previews_memory_budget_bytes,
            ))
            .child(meter_row(
                "tm-cache-gpu",
                text(cx, "taskManager.cacheGraphics"),
                caches.gpu_bytes,
                caches.gpu_budget_bytes,
            ));

        let host_mem_value = match (
            caches.host_available_memory_bytes,
            caches.host_total_memory_bytes,
        ) {
            (Some(free), Some(total)) => fill_placeholders(
                strings.text("taskManager.computerMemoryValue"),
                &[
                    ("free", strings.format_bytes(free)),
                    ("total", strings.format_bytes(total)),
                ],
            ),
            _ => strings.text("taskManager.computerMemoryUnknown").to_owned(),
        };
        let perf_mode_value = performance_mode_label(caches.performance_mode, &strings);

        let settings_link = div()
            .id("tm-open-settings")
            .role(Role::Button)
            .aria_label(text(cx, "taskManager.openSettings"))
            .keyboard_control(theme)
            .text_size(s(tokens::FONT_SIZE_XS))
            .text_color(theme.primary)
            .px(s(4.0))
            .rounded(s(3.0))
            .control_states(theme.raised, false)
            .child(text(cx, "taskManager.openSettings"))
            .on_click(cx.listener(|_, _, _, cx| {
                cx.emit(super::super::TabEvent::Workspace(Action::Reader(
                    crate::shell::catalog::Command::Settings,
                )));
            }));

        // Computer memory & performance mode: one line each.
        let computer_card = div()
            .when(!narrow, |el| el.w(s(340.0)).flex_shrink_0())
            .when(narrow, |el| el.w_full())
            .rounded(s(tokens::RADIUS))
            .border_1()
            .border_color(theme.border)
            .bg(theme.chrome)
            .p(s(14.0))
            .flex()
            .flex_col()
            .gap(s(10.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(s(tokens::FONT_SIZE_XS))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.strong)
                            .child(text(cx, "taskManager.sectionComputer")),
                    )
                    .child(settings_link),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(s(8.0))
                    .pb(s(8.0))
                    .border_b_1()
                    .border_color(theme.border)
                    .text_size(s(tokens::FONT_SIZE_XS))
                    .child(
                        div()
                            .text_color(theme.muted)
                            .child(text(cx, "taskManager.computerMemory")),
                    )
                    .child(
                        div()
                            .font_family(tokens::FONT_MONO[0])
                            .text_color(theme.strong)
                            .font_weight(FontWeight::MEDIUM)
                            .child(host_mem_value),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(s(8.0))
                    .text_size(s(tokens::FONT_SIZE_XS))
                    .child(
                        div()
                            .text_color(theme.muted)
                            .child(text(cx, "taskManager.performanceMode")),
                    )
                    .child(
                        div()
                            .text_color(theme.strong)
                            .font_weight(FontWeight::MEDIUM)
                            .truncate()
                            .child(perf_mode_value),
                    ),
            );

        let lower_section = div()
            .w_full()
            .mt(s(14.0))
            .flex()
            .when(narrow, |el| el.flex_col())
            .when(!narrow, |el| el.flex_row().items_start())
            .gap(s(12.0))
            .child(caches_card)
            .child(computer_card);

        let content = div()
            .w_full()
            .max_w(s(PAGE_MAX_WIDTH))
            .mx_auto()
            .px(s(if narrow { 14.0 } else { 24.0 }))
            .py(s(if narrow { 16.0 } else { 22.0 }))
            .flex()
            .flex_col()
            .child(header)
            // No table of zeros for the moment before the first sample.
            .when(measured, |el| {
                el.child(section_header)
                    .child(table_card)
                    .child(lower_section)
            });

        div()
            .id("task-manager-page")
            .debug_selector(|| "task-manager-page".into())
            .absolute()
            .inset_0()
            .overflow_hidden()
            .bg(settings_page::start_bg(dark))
            .child(
                div()
                    .id("task-manager-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&scroll_handle)
                    .child(content),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::catalog::LANGUAGES;
    use crate::viewport::tab::tests::test_options;
    use gpui::{TestAppContext, VisualTestContext, size};

    #[test]
    fn every_task_manager_key_exists_in_all_nine_locales_and_avoids_page_jargon() {
        let visible_keys = [
            "menu.taskManager",
            "taskManager.title",
            "taskManager.freeMemory",
            "taskManager.copyReport",
            "taskManager.reportCopied",
            "taskManager.freedMemory",
            "taskManager.nothingToFree",
            "taskManager.columnTask",
            "taskManager.columnMemory",
            "taskManager.columnProcessor",
            "taskManager.columnActivity",
            "taskManager.inTheApp",
            "taskManager.end",
            "taskManager.restart",
            "taskManager.total",
            "taskManager.sectionTasks",
            "taskManager.appProcesses",
            "taskManager.sectionCaches",
            "taskManager.sectionComputer",
            "taskManager.usedAllowed",
            "taskManager.cachePagePictures",
            "taskManager.cacheThumbnails",
            "taskManager.cachePreviews",
            "taskManager.cacheGraphics",
            "taskManager.computerMemory",
            "taskManager.computerMemoryValue",
            "taskManager.computerMemoryUnknown",
            "taskManager.performanceMode",
            "taskManager.openSettings",
            "taskManager.sortPausedHint",
            "taskManager.appSubtitle",
            "taskManager.pageReaderSubtitlePdf",
            "taskManager.pageReaderSubtitleDjvu",
            "taskManager.pageReaderDrawing",
            "taskManager.pageReaderIdle",
            "taskManager.assistantProgram",
            "taskManager.assistantServerExternal",
            "taskManager.assistantServerEmbedded",
            "taskManager.assistantServerExternalSubtitle",
            "taskManager.assistantServerEmbeddedSubtitle",
        ];
        let tooltip_keys = [
            "taskManager.memoryTooltipMac",
            "taskManager.memoryTooltipWindows",
            "taskManager.memoryTooltipLinuxPss",
            "taskManager.processorTooltip",
            "taskManager.memoryInfoLabel",
            "taskManager.processorInfoLabel",
            "taskManager.endTooltip",
            "taskManager.restartTooltip",
            "taskManager.restartBusyTooltip",
        ];
        let forbidden_in_page = ["tiles", "loopback", "mcp", "pss", "in-process"];
        for (idx, (code, _)) in LANGUAGES.iter().enumerate() {
            let strings = Strings::new(idx);
            for key in visible_keys.iter().chain(&tooltip_keys) {
                let value = strings.text(key);
                assert_ne!(value, *key, "missing translation {code}.{key}");
                assert!(!value.trim().is_empty(), "empty translation {code}.{key}");
            }
            let count = |n| strings.count("taskManager.processCount", n);
            assert!(count(1).starts_with("1 "), "{code}: {}", count(1));
            // French writes both forms alike.
            assert_eq!(count(1)[1..] == count(5)[1..], *code == "fr", "{code}");
            if *code == "en" {
                for key in visible_keys {
                    let lower = strings.text(key).to_ascii_lowercase();
                    for banned in forbidden_in_page {
                        assert!(
                            !lower.contains(banned),
                            "visible page string {key:?} must avoid jargon {banned:?}: {lower:?}"
                        );
                    }
                }
            }
        }
    }

    fn install_test_app(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            crate::application::install_test_workspace(cx);
            session::install(
                None,
                None,
                crate::workspace::recent::Recent::load(None, false).unwrap(),
                test_options(),
                (900.0, 672.0),
                cx,
            );
        });
    }

    #[gpui::test]
    fn only_an_open_visible_page_samples(cx: &mut TestAppContext) {
        install_test_app(cx);
        let handle = cx.open_window(size(px(900.), px(640.)), |window, cx| {
            Viewer::new(test_options(), "tm-test-1".into(), window, cx)
        });
        let viewer = handle.entity(cx).unwrap();
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        // The samples so far, and whether another one is due.
        let state = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            viewer.read_with(cx, |v, _| {
                let page = v.task_manager_page().unwrap();
                (page.sample_ticks, page.snapshot.is_waiting())
            })
        };
        cx.update(|window, cx| {
            viewer.update(cx, |v, cx| v.open_task_manager_page(window, cx));
            window.draw(cx).clear(cx);
        });
        assert!(cx.debug_bounds("task-manager-page").is_some());
        assert!(
            cx.debug_bounds("tm-table").is_none(),
            "a table of zeros before the first sample"
        );
        assert_eq!(state(&mut cx), (1, true));
        assert!(cx.debug_bounds("tm-table").is_some());
        cx.executor().advance_clock(SAMPLE_INTERVAL);
        assert_eq!(state(&mut cx), (2, true));

        cx.update(|_, cx| viewer.update(cx, |v, _| v.set_pane_visible(false)));
        cx.executor().advance_clock(SAMPLE_INTERVAL * 5);
        assert_eq!(state(&mut cx), (2, false), "a hidden tab samples nothing");

        viewer.update(&mut cx, |v, cx| {
            v.set_pane_visible(true);
            cx.notify();
        });
        cx.run_until_parked();
        cx.executor().advance_clock(SAMPLE_INTERVAL);
        assert_eq!(state(&mut cx), (3, true));

        // Closing drops the page with its timer.
        cx.update(|window, cx| {
            viewer.update(cx, |v, cx| v.close_task_manager_page(window, cx));
        });
        assert!(!viewer.read_with(&cx, |v, _| v.is_task_manager_page()));
    }

    #[gpui::test]
    fn copy_report_and_free_memory_and_narrow_dark_mode_work(cx: &mut TestAppContext) {
        install_test_app(cx);
        // Open in narrow window (500 px) in dark mode to exercise responsive stacking.
        let handle = cx.open_window(size(px(500.), px(640.)), |window, cx| {
            Viewer::new(test_options(), "tm-test-2".into(), window, cx)
        });
        let viewer = handle.entity(cx).unwrap();
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.update(|window, cx| {
            crate::shell::settings::Settings::set_preference(
                crate::shell::settings::PreferenceEdit::Dark(true),
                cx,
            );
            // Counts from the next start, so this run's report must not name it.
            crate::shell::settings::Settings::set_preference(
                crate::shell::settings::PreferenceEdit::PerformanceMode(PerformanceMode::High),
                cx,
            );
            viewer.update(cx, |v, cx| v.open_task_manager_page(window, cx));
        });
        cx.run_until_parked();
        cx.refresh().unwrap();

        // Wait until the background sample lands.
        assert!(viewer.read_with(&cx, |v, _| {
            v.task_manager_page()
                .and_then(|page| page.snapshot.shown())
                .is_some()
        }));
        assert!(cx.debug_bounds("task-manager-page").is_some());
        assert!(cx.debug_bounds("tm-free-memory").is_some());
        assert!(cx.debug_bounds("tm-copy-report").is_some());

        // Trigger Copy report and verify clipboard contains privacy notice & commit metadata.
        cx.update(|window, cx| {
            viewer.update(cx, |v, cx| {
                v.copy_task_manager_report(window, cx);
                v.free_all_rebuildable_memory(cx);
            });
        });
        cx.refresh().unwrap();
        let copied = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .expect("report must be written to clipboard");
        assert!(copied.contains("Document names omitted for privacy."));
        assert!(copied.contains("Total | Memory:"));
        assert!(copied.contains("Caches & Graphics Memory:"));
        let mode = crate::ledger::resources::start_mode().as_str();
        assert!(
            copied.contains(&format!("Performance mode: {mode} ")),
            "{copied}"
        );

        // The Help menu includes Task Manager, at any depth.
        fn lists_task_manager(entries: &[ui::MenuEntry<super::super::Choice>]) -> bool {
            entries.iter().any(|entry| match entry {
                ui::MenuEntry::Submenu { entries, .. } => lists_task_manager(entries),
                ui::MenuEntry::Item(item) => matches!(
                    item.value,
                    super::super::Choice::Command {
                        action: Action::TaskManager,
                        ..
                    }
                ),
                _ => false,
            })
        }
        let has_help_entry = cx.update(|window, cx| {
            viewer.read_with(cx, |v, cx| {
                lists_task_manager(&v.app_menu_entries(window, cx))
            })
        });
        assert!(
            has_help_entry,
            "Task Manager must appear in Help / More tools"
        );

        cx.update(|window, cx| {
            viewer.update(cx, |v, cx| v.close_task_manager_page(window, cx));
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn task_manager_controls_stay_stable_across_every_frame_during_sampling(
        cx: &mut TestAppContext,
    ) {
        install_test_app(cx);
        let handle = cx.open_window(size(px(900.), px(640.)), |window, cx| {
            Viewer::new(test_options(), "tm-every-frame".into(), window, cx)
        });
        let viewer = handle.entity(cx).unwrap();
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.update(|window, cx| {
            viewer.update(cx, |v, cx| v.open_task_manager_page(window, cx));
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let selectors = ["task-manager-page", "tm-free-memory", "tm-copy-report"];
        let frames = crate::ui::kept::assert_stable_across_frames_with_clock(
            &mut cx,
            &selectors,
            Some(SAMPLE_INTERVAL + Duration::from_millis(40)),
            |_| {},
        );
        assert!(
            frames[0].iter().all(|&seen| seen) && frames.last().unwrap().iter().all(|&seen| seen),
            "expected Task Manager controls present across sampling frames: {frames:?}"
        );
    }
}
