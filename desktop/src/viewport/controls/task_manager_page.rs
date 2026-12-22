//! Task Manager tab-like page (`Help > Task Manager` and More tools search).
//!
//! Samples live OS memory and processor usage once per second off the UI thread
//! strictly while open and visible. Closing the page or switching to another tab
//! stops sampling and drops all sampler state immediately (zero threads, timers,
//! or allocations when closed).

use super::{Viewer, settings_page, status_bar::settings_page_vertical_insets};
use crate::{
    assistant, jobs,
    ledger::{Tier, host_available_memory, host_memory},
    shell::{
        catalog::Strings,
        commands::Action,
        settings::{PerformanceMode, Settings},
        theme::{KeyboardControl, Theme},
    },
    task_manager::{
        self, CacheSummary, EndAction, ProcessKind, ReportContext, RowDescriptor, RowSample,
        Sampler, Snapshot, SortColumn, SortState, sys::MemoryMetric,
    },
    ui::{self, ProgressBar, TooltipExt as _, tokens},
    workspace::session,
};
use gpui::{
    AnyElement, App, ClipboardItem, Context, FontWeight, KeyDownEvent, Role, ScrollHandle,
    SharedString, Task, Window, div, prelude::*, px, rgba, svg,
};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
const NOTICE_LIFETIME: Duration = Duration::from_secs(4);
const PAGE_MAX_WIDTH: f32 = 1040.0;
const NARROW_LAYOUT_WIDTH: f32 = 640.0;

pub(super) struct TaskManagerPage {
    scroll: ScrollHandle,
    sampler: Option<Arc<Mutex<Sampler>>>,
    sample_task: Option<Task<()>>,
    snapshot: Option<Snapshot>,
    engine_version: Option<String>,
    engine_probed: bool,
    report_context: ReportContext,
    sort: SortState,
    pointer_over_table: bool,
    selected_row: Option<String>,
    notice: Option<(String, Instant)>,
    #[cfg(test)]
    sample_ticks: usize,
}

impl TaskManagerPage {
    fn new() -> Self {
        Self {
            scroll: ScrollHandle::new(),
            sampler: None,
            sample_task: None,
            snapshot: None,
            engine_version: None,
            engine_probed: false,
            report_context: ReportContext::default(),
            sort: SortState::default(),
            pointer_over_table: false,
            selected_row: None,
            notice: None,
            #[cfg(test)]
            sample_ticks: 0,
        }
    }

    pub(super) fn pause_sampling(&mut self) {
        self.sample_task = None;
        self.sampler = None;
    }

    fn current_notice(&self) -> Option<&str> {
        let (msg, at) = self.notice.as_ref()?;
        (at.elapsed() < NOTICE_LIFETIME).then_some(msg.as_str())
    }

    #[cfg(test)]
    pub(crate) fn is_sampling(&self) -> bool {
        self.sample_task.is_some() && self.sampler.is_some()
    }

    #[cfg(test)]
    pub(crate) fn sample_ticks(&self) -> usize {
        self.sample_ticks
    }

    #[cfg(test)]
    pub(crate) fn snapshot(&self) -> Option<&Snapshot> {
        self.snapshot.as_ref()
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

fn memory_tooltip(metric: MemoryMetric, strings: &Strings) -> String {
    let key = match metric {
        MemoryMetric::PhysFootprint => "taskManager.memoryTooltipMac",
        MemoryMetric::PrivateWorkingSet => "taskManager.memoryTooltipWindows",
        MemoryMetric::PrivateBytes => "taskManager.memoryTooltipWindowsFallback",
        MemoryMetric::Pss => "taskManager.memoryTooltipLinuxPss",
        MemoryMetric::RssMinusShared => "taskManager.memoryTooltipLinuxRss",
    };
    strings.text(key).to_owned()
}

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
        ProcessKind::PrintJob => "ph:printer",
        ProcessKind::CombineJob => "ph:stack",
        ProcessKind::SearchJob => "ph:magnifying-glass",
        ProcessKind::DocumentMutationJob => "ph:floppy-disk",
        ProcessKind::AssistantProgram => "ph:sparkle",
        ProcessKind::AssistantServer => "ph:wrench",
    }
}

fn classify_job(job: &jobs::JobSummary) -> (ProcessKind, &'static str, bool) {
    match job.kind.as_str() {
        "ocr" => (ProcessKind::OcrJob, "taskManager.jobOcr", true),
        "scan-detect" | "scan-convert" => (
            ProcessKind::ScanCleanupJob,
            "taskManager.jobScanCleanup",
            true,
        ),
        "optimize" => (ProcessKind::OptimizeJob, "taskManager.jobOptimize", true),
        "image-export" | "djvu-to-pdf" => (ProcessKind::ExportJob, "taskManager.jobExport", true),
        "images-to-pdf" => (ProcessKind::CombineJob, "taskManager.jobCombine", true),
        "search" => (ProcessKind::SearchJob, "taskManager.jobSearch", true),
        "pdf-structure" => (
            ProcessKind::DocumentMutationJob,
            "taskManager.jobSaving",
            false,
        ),
        "pdf-operation" => match job.operation.as_deref() {
            Some("printLayoutFile") => (ProcessKind::PrintJob, "taskManager.jobPrint", true),
            Some("extractPages") => (ProcessKind::ExportJob, "taskManager.jobExport", true),
            _ => (
                ProcessKind::DocumentMutationJob,
                "taskManager.jobSaving",
                false,
            ),
        },
        _ => (
            ProcessKind::DocumentMutationJob,
            "taskManager.jobSaving",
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

/// Collects lightweight descriptors + cache stats on the UI thread before dispatching
/// OS process sampling to `background_executor()`.
///
/// Must be called from a top-level `cx.update(|cx| ...)` (outside `update_window`),
/// where no `Workspace` root entity is mutably borrowed, so every open window's tabs
/// are readable without re-entrancy.
fn collect_sampling_inputs(
    screen_scale: f32,
    gpu_device: Option<String>,
    gpu_driver: Option<String>,
    cx: &App,
) -> (Vec<RowDescriptor>, CacheSummary, ReportContext) {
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
    let mut total_thumb_gpu = 0u64;
    let mut total_preview_ram = 0u64;
    let mut total_preview_ram_cap = 0u64;
    let mut total_preview_disk = 0u64;

    for ws_handle in &workspaces {
        let Ok(ws) = ws_handle.read(cx) else { continue };
        let (_, tabs) = ws.agent_tabs();
        for (_, _, _, viewer) in tabs {
            let Some(info) = viewer.read(cx).task_manager_doc_info(cx) else {
                continue;
            };
            total_page_cpu = total_page_cpu.saturating_add(info.tile_breakdown.page_cpu_bytes);
            total_thumb_cpu =
                total_thumb_cpu.saturating_add(info.tile_breakdown.thumbnail_cpu_bytes);
            total_thumb_gpu =
                total_thumb_gpu.saturating_add(info.tile_breakdown.thumbnail_gpu_bytes);
            total_preview_ram = total_preview_ram.saturating_add(info.preview_memory_bytes);
            total_preview_ram_cap =
                total_preview_ram_cap.saturating_add(info.preview_memory_budget_bytes);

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
    let open_doc_bytes: u64 = docs_by_key.values().map(|a| a.doc.file_bytes).sum();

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
        report_activity: None,
        can_end: false,
        end_action: None,
    });

    // 2. Open document page readers (deduplicated per reader PID / document_key).
    let mut seen_reader_pids: HashMap<u32, usize> = HashMap::new();
    for (&doc_key, agg) in &docs_by_key {
        let doc = &agg.doc;
        if let Some(pid) = doc.reader_pid
            && seen_reader_pids.contains_key(&pid)
        {
            continue;
        }
        if let Some(pid) = doc.reader_pid {
            seen_reader_pids.insert(pid, descriptors.len());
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
            label: doc.name.clone(),
            subtitle,
            document_name: Some(doc.name.clone()),
            root_pid: doc.reader_pid,
            in_process: false,
            activity,
            report_activity: None,
            can_end: !doc.mutating && doc.reader_pid.is_some(),
            end_action: Some(EndAction::RestartReader {
                document_key: doc_key,
            }),
        });
    }

    // 3. Active background jobs (OCR, scan cleanup, optimize, export, print, combine;
    //    save/mutation jobs appear ONLY while running and never offer End).
    if let Some(supervisor) = jobs::existing_app() {
        for job in supervisor.active_jobs() {
            let (kind, title_key, cancellable) = classify_job(&job);
            if kind == ProcessKind::DocumentMutationJob && job.phase != jobs::Phase::Running {
                continue;
            }
            let doc_name = job
                .input
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned());
            let base_label = strings.text(title_key);
            let label = match &doc_name {
                Some(name) => format!("{base_label}: {name}"),
                None => base_label.to_owned(),
            };
            let activity = match job.phase {
                jobs::Phase::Queued => strings.text("taskManager.jobQueued").to_owned(),
                jobs::Phase::Stopping => strings.text("taskManager.jobStopping").to_owned(),
                jobs::Phase::Running | jobs::Phase::Ended => match job.progress {
                    Some((done, total)) if total > 0 => {
                        let pct = ((u64::from(done) * 100) / u64::from(total)).min(100);
                        fill_placeholders(
                            strings.text("taskManager.jobProgress"),
                            &[
                                ("completed", done.to_string()),
                                ("total", total.to_string()),
                                ("percent", pct.to_string()),
                            ],
                        )
                    }
                    _ => strings.text("taskManager.jobRunning").to_owned(),
                },
            };
            descriptors.push(RowDescriptor {
                id: format!("job:{}", job.id),
                kind,
                label,
                subtitle: strings.text("taskManager.jobSubtitle").to_owned(),
                document_name: doc_name,
                root_pid: job.engine_pid,
                in_process: false,
                activity,
                report_activity: None,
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
            id: format!("assistant:{}:{}", prog.instance, prog.tab),
            kind: ProcessKind::AssistantProgram,
            label,
            subtitle: strings
                .text("taskManager.assistantProgramSubtitle")
                .to_owned(),
            document_name: None,
            root_pid: Some(prog.pid),
            in_process: false,
            activity,
            report_activity: None,
            can_end: true,
            end_action: Some(EndAction::StopAssistantProgram {
                instance: prog.instance,
                tab: prog.tab,
                document: prog.document,
            }),
        });
    }
    if let Some(ext) = assistant_info.external_server {
        let activity = if ext.active_requests > 0 {
            fill_placeholders(
                strings.text("taskManager.assistantServerHandling"),
                &[("count", ext.active_requests.to_string())],
            )
        } else {
            fill_placeholders(
                strings.text("taskManager.assistantServerListening"),
                &[("port", ext.port.to_string())],
            )
        };
        descriptors.push(RowDescriptor {
            id: "assistant-server:external".into(),
            kind: ProcessKind::AssistantServer,
            label: strings
                .text("taskManager.assistantServerExternal")
                .to_owned(),
            subtitle: strings
                .text("taskManager.assistantServerExternalSubtitle")
                .to_owned(),
            document_name: None,
            root_pid: None,
            in_process: true,
            activity,
            report_activity: Some(format!(
                "External MCP loopback 127.0.0.1:{} ({} active requests)",
                ext.port, ext.active_requests
            )),
            can_end: false,
            end_action: None,
        });
    }
    if let Some(emb) = assistant_info.embedded_server {
        let activity = if emb.active_requests > 0 {
            fill_placeholders(
                strings.text("taskManager.assistantServerHandling"),
                &[("count", emb.active_requests.to_string())],
            )
        } else {
            fill_placeholders(
                strings.text("taskManager.assistantServerListening"),
                &[("port", emb.port.to_string())],
            )
        };
        descriptors.push(RowDescriptor {
            id: "assistant-server:embedded".into(),
            kind: ProcessKind::AssistantServer,
            label: strings
                .text("taskManager.assistantServerEmbedded")
                .to_owned(),
            subtitle: strings
                .text("taskManager.assistantServerEmbeddedSubtitle")
                .to_owned(),
            document_name: None,
            root_pid: None,
            in_process: true,
            activity,
            report_activity: Some(format!(
                "Embedded MCP loopback 127.0.0.1:{} ({} active requests)",
                emb.port, emb.active_requests
            )),
            can_end: false,
            end_action: None,
        });
    }

    // 5. Internal caches, graphics memory, host RAM, and performance mode.
    let pool = crate::viewport::pool_snapshot(cx).unwrap_or_else(|| {
        let mem = host_memory();
        crate::viewport::PoolSnapshot {
            policy: crate::ledger::Policy::for_memory(mem),
            gpu_bytes: 0,
            gpu_peak_bytes: 0,
            tier: Some(Tier::for_memory(mem)),
        }
    });
    let logical_cpus = std::thread::available_parallelism().map_or(1, usize::from);
    let caches = CacheSummary {
        page_tiles_cpu_bytes: total_page_cpu,
        page_tiles_cpu_budget_bytes: pool.policy.cpu_bytes,
        thumbnails_bytes: total_thumb_cpu.saturating_add(total_thumb_gpu),
        thumbnails_budget_bytes: pool.policy.pool_bytes(),
        previews_memory_bytes: total_preview_ram,
        previews_memory_budget_bytes: total_preview_ram_cap
            .max(crate::preview_cache::MAX_IN_MEMORY_BYTES as u64),
        previews_disk_bytes: total_preview_disk,
        gpu_bytes: pool.gpu_bytes,
        gpu_budget_bytes: pool.policy.gpu_bytes,
        gpu_peak_bytes: pool.gpu_peak_bytes,
        host_total_memory_bytes: host_memory(),
        host_available_memory_bytes: host_available_memory(),
        performance_mode: settings.performance_mode,
        memory_tier: pool.tier,
        logical_cpus,
    };

    let report_ctx = ReportContext {
        app_name: crate::version::product_name().to_owned(),
        app_version: crate::version::APP_VERSION.to_owned(),
        app_commit: option_env!("EVB_BUILD_COMMIT")
            .unwrap_or("unknown")
            .to_owned(),
        engine_version: None,
        screen_scale,
        ui_scale: settings.scale(),
        gpu_device,
        gpu_driver,
        open_document_count: open_doc_count,
        open_document_pages: open_doc_pages,
        open_document_bytes: open_doc_bytes,
    };

    (descriptors, caches, report_ctx)
}

impl Viewer {
    pub(crate) fn is_task_manager_page(&self) -> bool {
        self.controls.task_manager_page.is_some()
    }

    pub(crate) fn pause_task_manager_sampling(&mut self) {
        if let Some(page) = self.controls.task_manager_page.as_mut() {
            page.pause_sampling();
        }
    }

    pub(crate) fn open_task_manager_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        self.close_zoom_popover(super::FocusReturn::None, window, cx);
        self.controls.settings_page = None;
        self.controls.combine_page = None;
        if self.controls.task_manager_page.is_none() {
            self.controls.task_manager_page = Some(TaskManagerPage::new());
        }
        self.ensure_task_manager_sampling(window, cx);
        cx.notify();
    }

    pub(super) fn close_task_manager_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.controls.task_manager_page.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    /// Starts the 1-second off-UI-thread sampling loop if open and visible.
    fn ensure_task_manager_sampling(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.pane_visible {
            self.pause_task_manager_sampling();
            return;
        }
        let Some(page) = self.controls.task_manager_page.as_mut() else {
            return;
        };
        if page.sample_task.is_some() {
            return;
        }
        let sampler = page
            .sampler
            .get_or_insert_with(|| Arc::new(Mutex::new(Sampler::new())))
            .clone();
        let needs_engine_probe = !page.engine_probed;
        let window_handle = window.window_handle();

        page.sample_task = Some(cx.spawn(async move |this, cx| {
            let mut probe_engine = needs_engine_probe;
            loop {
                // Step 1: check visibility and read window-level scale/GPU metadata inside
                // `update_window` without reading `Workspace` entities (which `update_window`
                // borrows mutably for the current window).
                let window_meta = cx.update_window(window_handle, |_, window, cx| {
                    let visible = this
                        .read_with(cx, |v, _| {
                            v.pane_visible && v.controls.task_manager_page.is_some()
                        })
                        .unwrap_or(false);
                    visible.then(|| (window.scale_factor(), task_manager::gpu_info(window)))
                });
                let (screen_scale, (gpu_device, gpu_driver)) = match window_meta {
                    Ok(Some(meta)) => meta,
                    _ => return,
                };
                // Step 2: once `update_window` releases the root `Workspace` borrow, read all
                // open workspaces, document page readers, jobs, assistant processes, and caches.
                let (descriptors, caches, mut report_ctx) = cx
                    .update(|cx| collect_sampling_inputs(screen_scale, gpu_device, gpu_driver, cx));
                let sampler_bg = sampler.clone();
                let do_probe = probe_engine;
                probe_engine = false;
                let self_pid = std::process::id();
                let (snapshot, engine_ver) = cx
                    .background_executor()
                    .spawn(async move {
                        let ver = if do_probe {
                            task_manager::probe_engine_version()
                        } else {
                            None
                        };
                        let snap = sampler_bg
                            .lock()
                            .unwrap()
                            .sample(self_pid, descriptors, caches);
                        (snap, ver)
                    })
                    .await;

                let keep_going = this
                    .update(cx, |viewer, cx| {
                        let Some(page) = viewer.controls.task_manager_page.as_mut() else {
                            return false;
                        };
                        if !viewer.pane_visible {
                            page.pause_sampling();
                            return false;
                        }
                        if do_probe {
                            page.engine_probed = true;
                            if let Some(ver) = engine_ver {
                                page.engine_version = Some(ver);
                            }
                        }
                        report_ctx.engine_version = page.engine_version.clone();
                        page.report_context = report_ctx;
                        page.snapshot = Some(snapshot);
                        #[cfg(test)]
                        {
                            page.sample_ticks += 1;
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);

                if !keep_going {
                    return;
                }
                cx.background_executor().timer(SAMPLE_INTERVAL).await;
            }
        }));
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
                let Some(page) = self.controls.task_manager_page.as_mut() else {
                    return false;
                };
                let Some(snapshot) = page.snapshot.as_ref() else {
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
        let self_id = cx.entity_id();
        match action {
            EndAction::RestartReader { document_key } => {
                // Defer out of `Window::update` so `cx.windows()` includes the active window.
                cx.spawn(async move |this, cx| {
                    cx.update(|cx| {
                        let mut restarted_process = false;
                        for ws_handle in all_workspaces(cx) {
                            let Ok(ws) = ws_handle.read(cx) else { continue };
                            let viewers: Vec<_> = ws
                                .agent_tabs()
                                .1
                                .into_iter()
                                .map(|(_, _, _, v)| v.clone())
                                .collect();
                            for viewer in viewers {
                                if viewer.entity_id() == self_id {
                                    continue;
                                }
                                let matches = viewer
                                    .read(cx)
                                    .task_manager_doc_info(cx)
                                    .is_some_and(|info| {
                                        info.document_key == document_key && !info.mutating
                                    });
                                if matches {
                                    let restart_proc = !restarted_process;
                                    restarted_process = true;
                                    viewer.update(cx, |v, cx| {
                                        v.restart_page_reader(restart_proc, cx)
                                    });
                                }
                            }
                        }
                    });
                    let _ = this.update(cx, |_, cx| cx.notify());
                })
                .detach();
            }
            EndAction::CancelJob { job_id } => {
                if let Some(supervisor) = jobs::existing_app() {
                    supervisor.cancel(job_id);
                }
            }
            EndAction::CancelSearch { .. } => {}
            EndAction::StopAssistantProgram {
                instance,
                tab,
                document,
            } => {
                assistant::runtime::stop_provider(instance, tab, document, cx);
            }
        }
        cx.notify();
    }

    fn free_all_rebuildable_memory(&mut self, cx: &mut Context<Self>) {
        // Defer out of `Window::update` so `cx.windows()` includes the active window.
        cx.spawn(async move |this, cx| {
            let freed = cx.update(|cx| {
                let mut freed = 0u64;
                for ws_handle in all_workspaces(cx) {
                    let Ok(ws) = ws_handle.read(cx) else { continue };
                    let viewers: Vec<_> = ws
                        .agent_tabs()
                        .1
                        .into_iter()
                        .map(|(_, _, _, v)| v.clone())
                        .collect();
                    for viewer in viewers {
                        freed = freed.saturating_add(
                            viewer.update(cx, |v, cx| v.free_rebuildable_caches(cx)),
                        );
                    }
                }
                crate::tiles::trim_allocator();
                freed
            });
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
                if let Some(page) = viewer.controls.task_manager_page.as_mut() {
                    page.notice = Some((msg, Instant::now()));
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn copy_task_manager_report(&mut self, window: &Window, cx: &mut Context<Self>) {
        let strings = cx.global::<Settings>().active.strings.clone();
        let Some(page) = self.controls.task_manager_page.as_mut() else {
            return;
        };
        let Some(snapshot) = page.snapshot.as_ref() else {
            return;
        };
        let mut ctx = page.report_context.clone();
        ctx.screen_scale = window.scale_factor();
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
        if self.pane_visible {
            self.ensure_task_manager_sampling(window, cx);
        }
        let dark = cx.global::<Settings>().active.dark;
        let strings = cx.global::<Settings>().active.strings.clone();
        let pane_width = self.effective_pane_width(window);
        let narrow = pane_width < NARROW_LAYOUT_WIDTH * scale;
        let s = |v: f32| px(v * scale);
        let (top_inset, bottom_inset) = settings_page_vertical_insets(scale);
        let display_font = ui::display_font(cx);

        let now = Instant::now();
        let (
            snapshot_opt,
            ordered_indices,
            sort_col,
            sort_desc,
            pointer_over_table,
            selected_row,
            notice,
            scroll_handle,
        ) = {
            let page = self
                .controls
                .task_manager_page
                .as_mut()
                .expect("task_manager_page present");
            let ordered = page
                .snapshot
                .as_ref()
                .map(|snap| {
                    page.sort
                        .ordered_indices(&snap.rows, now, page.pointer_over_table)
                })
                .unwrap_or_default();
            (
                page.snapshot.clone(),
                ordered,
                page.sort.column,
                page.sort.descending,
                page.pointer_over_table,
                page.selected_row.clone(),
                page.current_notice().map(str::to_owned),
                page.scroll.clone(),
            )
        };

        let metric = snapshot_opt
            .as_ref()
            .map_or_else(MemoryMetric::platform_default, |snap| snap.metric);
        let logical_cpus = snapshot_opt.as_ref().map_or_else(
            || std::thread::available_parallelism().map_or(1, usize::from),
            |snap| snap.caches.logical_cpus,
        );
        let mem_tip = memory_tooltip(metric, &strings);
        let cpu_tip = processor_tooltip(logical_cpus, &strings);

        // Header: display title + Free memory + Copy report (two buttons only; no subtitle).
        let free_label = text(cx, "taskManager.freeMemory");
        let copy_label = text(cx, "taskManager.copyReport");
        let palette = if dark { tokens::DARK } else { tokens::LIGHT };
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
            .cursor_pointer()
            .hover(move |st| st.bg(theme.hover))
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
            .cursor_pointer()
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
                .cursor_pointer()
                .hover(move |st| st.text_color(theme.strong))
                .child(label)
                .when_some(caret, |el, icon| {
                    el.child(svg().path(icon).size(s(11.0)).text_color(theme.primary))
                })
                .on_click(cx.listener(move |viewer, _, _, cx| {
                    if let Some(page) = viewer.controls.task_manager_page.as_mut()
                        && let Some(snap) = page.snapshot.as_ref()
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
            .w_full()
            .flex()
            .flex_col()
            .on_hover(cx.listener(|viewer, hovered: &bool, _, cx| {
                if let Some(page) = viewer.controls.task_manager_page.as_mut()
                    && page.pointer_over_table != *hovered
                {
                    page.pointer_over_table = *hovered;
                    cx.notify();
                }
            }));

        if let Some(snapshot) = snapshot_opt.as_ref() {
            for (display_idx, &row_idx) in ordered_indices.iter().enumerate() {
                let row: &RowSample = &snapshot.rows[row_idx];
                let row_id = row.descriptor.id.clone();
                let is_selected = selected_row.as_deref() == Some(row_id.as_str());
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
                        .map(|v| format!("{v:.1}%"))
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
                            .aria_label(format!("{btn_label}: {}", row.descriptor.label))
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
                                b.cursor_pointer().hover(move |st| {
                                    if is_restart {
                                        st.bg(theme.hover).border_color(theme.primary)
                                    } else {
                                        st.bg(danger_bg)
                                            .border_color(theme.error)
                                            .text_color(theme.error)
                                    }
                                })
                            })
                            .child(btn_label)
                            .app_tooltip(SharedString::from(tip), "");
                        if enabled {
                            el.on_click(cx.listener(move |viewer, _, _, cx| {
                                viewer.execute_end_action(end_action.clone(), cx);
                            }))
                            .into_any_element()
                        } else {
                            el.into_any_element()
                        }
                    });

                let row_el_id = SharedString::from(format!("tm-row-{row_id}"));
                let select_id = row_id.clone();
                let subtitle_line = if narrow && !row.descriptor.activity.is_empty() {
                    if row.descriptor.subtitle.is_empty() {
                        row.descriptor.activity.clone()
                    } else {
                        format!("{} · {}", row.descriptor.subtitle, row.descriptor.activity)
                    }
                } else {
                    row.descriptor.subtitle.clone()
                };

                let row_view = div()
                    .id(row_el_id)
                    .w_full()
                    .flex()
                    .items_center()
                    .px(s(12.0))
                    .py(s(8.0))
                    .when(display_idx > 0, |el| {
                        el.border_t_1().border_color(theme.border)
                    })
                    .when(is_selected, |el| el.bg(theme.selected))
                    .hover(move |st| st.bg(theme.hover))
                    .on_click(cx.listener(move |viewer, _, _, cx| {
                        if let Some(page) = viewer.controls.task_manager_page.as_mut() {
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
                                            .child(row.descriptor.label.clone()),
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
                                .truncate()
                                .child(row.descriptor.activity.clone()),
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
            .and_then(|snap| snap.total_cpu_percent.map(|v| format!("{v:.1}%")))
            .unwrap_or_else(|| "-".into());
        let total_proc_text = snapshot_opt
            .as_ref()
            .map(|snap| {
                fill_placeholders(
                    strings.text("taskManager.processCount"),
                    &[("count", snap.total_process_count.to_string())],
                )
            })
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
                    .justify_between()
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
            .cursor_pointer()
            .px(s(4.0))
            .rounded(s(3.0))
            .hover(move |st| st.bg(theme.hover))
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
            .child(section_header)
            .child(table_card)
            .child(lower_section);

        div()
            .id("task-manager-page")
            .debug_selector(|| "task-manager-page".into())
            .absolute()
            .inset_0()
            .top(px(top_inset))
            .bottom(px(bottom_inset))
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
            "taskManager.columnActions",
            "taskManager.inTheApp",
            "taskManager.end",
            "taskManager.restart",
            "taskManager.total",
            "taskManager.processCount",
            "taskManager.sectionTasks",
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
            "taskManager.memoryTooltipWindowsFallback",
            "taskManager.memoryTooltipLinuxPss",
            "taskManager.memoryTooltipLinuxRss",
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
    fn task_manager_zero_cost_when_closed_or_hidden_and_samples_when_visible(
        cx: &mut TestAppContext,
    ) {
        let _guard = task_manager::sampler_test_guard();
        install_test_app(cx);
        let baseline = task_manager::active_sampler_count();
        let handle = cx.open_window(size(px(900.), px(640.)), |window, cx| {
            Viewer::new(test_options(), "tm-test-1".into(), window, cx)
        });
        let viewer = handle.entity(cx).unwrap();
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.refresh().unwrap();
        cx.run_until_parked();

        // Closed: zero samplers, zero page state.
        assert!(!viewer.read_with(&cx, |v, _| v.is_task_manager_page()));
        assert_eq!(task_manager::active_sampler_count(), baseline);

        // Open and visible: starts sampling off the UI thread.
        cx.update(|window, cx| {
            viewer.update(cx, |v, cx| v.open_task_manager_page(window, cx));
        });
        cx.refresh().unwrap();
        cx.run_until_parked();
        assert!(viewer.read_with(&cx, |v, _| v.is_task_manager_page()));
        assert_eq!(task_manager::active_sampler_count(), baseline + 1);
        let (sampling, has_snap, ticks_while_open) = viewer.read_with(&cx, |v, _| {
            let page = v.controls.task_manager_page.as_ref().unwrap();
            (
                page.is_sampling(),
                page.snapshot().is_some(),
                page.sample_ticks(),
            )
        });
        assert!(sampling);
        assert!(
            has_snap,
            "first sample must populate while open and visible"
        );
        assert!(ticks_while_open >= 1);

        // Hidden tab (pane_visible = false): immediately pauses and drops sampler.
        cx.update(|_, cx| {
            viewer.update(cx, |v, _| v.set_pane_visible(false));
        });
        cx.run_until_parked();
        assert_eq!(
            task_manager::active_sampler_count(),
            baseline,
            "hidden tab must drop sampler"
        );
        assert!(!viewer.read_with(&cx, |v, _| {
            v.controls.task_manager_page.as_ref().unwrap().is_sampling()
        }));

        // Visible again: resumes sampling.
        cx.update(|_, cx| {
            viewer.update(cx, |v, cx| {
                v.set_pane_visible(true);
                cx.notify();
            });
        });
        cx.refresh().unwrap();
        cx.run_until_parked();
        assert_eq!(task_manager::active_sampler_count(), baseline + 1);

        // Closed: drops everything back to baseline zero.
        cx.update(|window, cx| {
            viewer.update(cx, |v, cx| v.close_task_manager_page(window, cx));
        });
        cx.run_until_parked();
        assert!(!viewer.read_with(&cx, |v, _| v.is_task_manager_page()));
        assert_eq!(
            task_manager::active_sampler_count(),
            baseline,
            "closed Task Manager must leave zero active samplers"
        );
    }

    #[gpui::test]
    fn copy_report_and_free_memory_and_narrow_dark_mode_work(cx: &mut TestAppContext) {
        let _guard = task_manager::sampler_test_guard();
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
            viewer.update(cx, |v, cx| v.open_task_manager_page(window, cx));
        });
        cx.run_until_parked();
        cx.refresh().unwrap();

        // Wait until the background sample lands.
        assert!(viewer.read_with(&cx, |v, _| {
            v.controls
                .task_manager_page
                .as_ref()
                .and_then(TaskManagerPage::snapshot)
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

        // Verify Help menu and More tools entries include Task Manager.
        let has_help_entry = cx.update(|window, cx| {
            viewer.read_with(cx, |v, cx| {
                let entries = v.app_menu_entries(window, cx);
                entries.iter().any(|entry| match entry {
                    ui::MenuEntry::Submenu { entries, .. } => entries.iter().any(|child| {
                        matches!(
                            child,
                            ui::MenuEntry::Item(item)
                                if matches!(
                                    item.value,
                                    super::super::Choice::Command {
                                        action: Action::TaskManager,
                                        ..
                                    }
                                )
                        )
                    }),
                    _ => false,
                })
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
}
