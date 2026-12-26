//! Task Manager tab-like page (`Help > Task Manager` and More tools search).
//!
//! Drawing the page asks for the next sample, once a second and off the UI thread. A closed page,
//! a hidden tab or a window that draws no frames therefore samples nothing.

use super::{Viewer, settings_page};
use crate::ui::ControlStates as _;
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
        Sampler, Snapshot, SortColumn, SortState, StopTarget, UserJobDescriptor, UserJobSample,
    },
    ui::{self, Kept, ProgressBar, TooltipExt as _, tokens},
    workspace::session,
};
use gpui::{
    AnyElement, App, ClickEvent, ClipboardItem, Context, FontWeight, KeyDownEvent, Role,
    ScrollHandle, SharedString, Window, div, prelude::*, px, svg,
};
use std::{
    collections::{BTreeMap, HashSet},
    path::PathBuf,
    time::{Duration, Instant},
};

const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
const NOTICE_LIFETIME: Duration = Duration::from_secs(4);
const PAGE_MAX_WIDTH: f32 = 1040.0;
const HIDE_PROCESSOR_WIDTH: f32 = 900.0;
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
    /// Job IDs whose Stop button was already pressed (cannot be pressed twice; answers at once).
    stopping_jobs: HashSet<u64>,
    notice: Option<(String, Instant)>,
    #[cfg(test)]
    sample_ticks: usize,
}

impl TaskManagerPage {
    fn current_notice(&self) -> Option<&str> {
        let (msg, at) = self.notice.as_ref()?;
        (at.elapsed() < NOTICE_LIFETIME).then_some(msg.as_str())
    }

    fn apply_stopping_state(&mut self, job_id: u64, strings: &Strings) {
        let Some(mut snap) = self.snapshot.shown().cloned() else {
            return;
        };
        let target_id = format!("job:{job_id}");
        let stopping = strings.text("taskManager.jobStopping").to_owned();
        for job in &mut snap.jobs {
            if job.descriptor.job_id == job_id {
                job.descriptor.can_stop = false;
                job.descriptor.status = stopping.clone();
                job.descriptor.fraction = None;
            }
        }
        for row in &mut snap.rows {
            if row.descriptor.id == target_id {
                row.descriptor.can_end = false;
                row.descriptor.activity = stopping.clone();
            }
        }
        self.next_sample_key = self.next_sample_key.wrapping_add(1);
        self.snapshot.set_ready(self.next_sample_key, snap);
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

fn classify_user_job(kind: jobs::UserJobKind) -> (ProcessKind, &'static str) {
    match kind {
        jobs::UserJobKind::Ocr => (ProcessKind::OcrJob, "taskManager.jobOcr"),
        jobs::UserJobKind::ScanCleanup => {
            (ProcessKind::ScanCleanupJob, "taskManager.jobScanCleanup")
        }
        jobs::UserJobKind::Optimize => (ProcessKind::OptimizeJob, "taskManager.jobOptimize"),
        jobs::UserJobKind::Export(_) => (ProcessKind::ExportJob, "taskManager.jobExport"),
        jobs::UserJobKind::Combine => (ProcessKind::CombineJob, "taskManager.jobCombine"),
    }
}

/// The row, its title and whether `End` may stop an internal background job.
fn classify_job(kind: &str, detail: Option<&str>) -> (ProcessKind, &'static str, bool) {
    match kind {
        "ocr" => (ProcessKind::OcrJob, "taskManager.jobOcr", true),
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
        "pdf-operation" if detail == Some("extractPages") => {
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

fn format_user_job_pages(done: u32, total: u32, left: Option<u64>, strings: &Strings) -> String {
    let count = strings
        .count("taskManager.jobPagesProgress", total as usize)
        .replace(
            "{completed}",
            &strings.format_uint(u64::from(done.min(total))),
        );
    jobs::eta::with_time(count, left, strings)
}

fn format_user_job_files(done: u32, total: u32, left: Option<u64>, strings: &Strings) -> String {
    let count = strings
        .count("taskManager.jobFilesProgress", total as usize)
        .replace(
            "{completed}",
            &strings.format_uint(u64::from(done.min(total))),
        );
    jobs::eta::with_time(count, left, strings)
}

/// Formats one user job's progress text and bar fraction.
fn user_job_progress(job: &jobs::JobSummary, strings: &Strings) -> (String, Option<f32>) {
    match job.phase {
        jobs::Phase::Queued => (strings.text("taskManager.jobWaiting").to_owned(), Some(0.0)),
        jobs::Phase::Stopping => (strings.text("taskManager.jobStopping").to_owned(), None),
        jobs::Phase::Running | jobs::Phase::Ended => {
            if job.kind == "images-to-pdf" && job.writing {
                return (
                    strings.text("combinePdf.progressWriting").to_owned(),
                    Some(1.0),
                );
            }
            if job.kind == "images-to-pdf"
                && job.progress.is_some_and(|(_, total)| total == 1)
                && let Some((page, pages)) = job.input_pages
                && pages > 0
            {
                let frac = (page.min(pages) as f32 / pages as f32).clamp(0.0, 1.0);
                return (
                    format_user_job_pages(page, pages, job.left, strings),
                    Some(frac),
                );
            }
            match job.progress {
                Some((done, total)) if total > 0 => {
                    let frac = (done as f32 / total as f32).clamp(0.0, 1.0);
                    let status = match job.kind.as_str() {
                        "images-to-pdf" => format_user_job_files(done, total, job.left, strings),
                        "optimize" => {
                            if total > 4 && (total - 4).is_multiple_of(2) {
                                let pages = (total - 4) / 2;
                                let done_pages = (done.min(total - 4) / 2).min(pages);
                                format_user_job_pages(done_pages, pages, job.left, strings)
                            } else {
                                strings.text("taskManager.jobRunning").to_owned()
                            }
                        }
                        "image-export"
                            if job.detail.as_deref() == Some("multipage-tiff")
                                && total.is_multiple_of(2) =>
                        {
                            let pages = total / 2;
                            let done_pages = (done / 2).min(pages);
                            format_user_job_pages(done_pages, pages, job.left, strings)
                        }
                        _ => format_user_job_pages(done, total, job.left, strings),
                    };
                    (status, Some(frac))
                }
                _ => (strings.text("taskManager.jobRunning").to_owned(), None),
            }
        }
    }
}

fn fallback_combine_name(names: &[String], strings: &Strings) -> Option<String> {
    let first = names.first()?;
    if names.len() <= 1 {
        Some(first.clone())
    } else {
        Some(format!(
            "{first} · {}",
            strings.count("combinePdf.fileCount", names.len())
        ))
    }
}

fn partition_job_summaries(
    jobs: Vec<jobs::JobSummary>,
    open_docs: &BTreeMap<u64, String>,
    open_combines: &BTreeMap<u64, String>,
    strings: &Strings,
) -> (Vec<UserJobDescriptor>, Vec<RowDescriptor>) {
    let mut user_jobs = Vec::new();
    let mut internal_rows = Vec::new();

    for job in jobs {
        let (tab_name, has_tab) = if let Some(name) = open_docs.get(&job.owner) {
            (Some(name.clone()), true)
        } else if let Some(name) = open_combines.get(&job.owner) {
            (Some(name.clone()), true)
        } else {
            (None, false)
        };
        let doc_name = tab_name
            .or_else(|| job.display_name.clone())
            .or_else(|| fallback_combine_name(&job.names, strings))
            .or_else(|| {
                job.input
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
            });

        if let Some(user_kind) = job.user_job {
            let (kind, title_key) = classify_user_job(user_kind);
            let (status, fraction) = user_job_progress(&job, strings);
            user_jobs.push(UserJobDescriptor {
                id: format!("job:{}", job.id),
                job_id: job.id,
                target: match user_kind {
                    jobs::UserJobKind::Export(run) => StopTarget::Export(run),
                    jobs::UserJobKind::Combine => StopTarget::Combine(job.owner),
                    _ => StopTarget::Engine,
                },
                owner: job.owner,
                kind,
                label: strings.text(title_key).to_owned(),
                document_name: doc_name,
                has_tab,
                status,
                fraction,
                root_pid: job.engine_pid,
                can_stop: job.phase != jobs::Phase::Stopping,
            });
            continue;
        }

        let (kind, title_key, cancellable) = classify_job(&job.kind, job.detail.as_deref());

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
        internal_rows.push(RowDescriptor {
            id: format!("job:{}", job.id),
            kind,
            label: strings.text(title_key).to_owned(),
            subtitle: strings.text("taskManager.jobSubtitle").to_owned(),
            document_name: doc_name,
            root_pid: job.engine_pid,
            in_process: false,
            activity,
            can_end: cancellable && job.phase != jobs::Phase::Stopping,
            end_action: cancellable.then_some(EndAction::CancelJob {
                job_id: job.id,
                target: StopTarget::Engine,
            }),
        });
    }

    (user_jobs, internal_rows)
}

fn all_workspaces(cx: &App) -> Vec<crate::workspace::window::WorkspaceHandle> {
    if cx.has_global::<session::Session>() {
        session::workspaces(cx)
    } else {
        Vec::new()
    }
}

/// A completed engine step can leave its outer operation validating or publishing.
fn stop_outer_run(target: StopTarget, cx: &mut App) -> bool {
    match target {
        StopTarget::Engine => return false,
        StopTarget::Export(run) if session::stop_extraction(run, cx) => return true,
        _ => {}
    }
    for workspace in all_workspaces(cx) {
        let Ok(ws) = workspace.read(cx) else { continue };
        let found = ws.agent_tabs().1.into_iter().find_map(|(_, _, _, viewer)| {
            let v = viewer.read(cx);
            let matches = match target {
                StopTarget::Combine(owner) => v.combine_job_owner() == Some(owner),
                StopTarget::Export(run) => v.export_job().is_some_and(|(job, _)| job.run == run),
                StopTarget::Engine => false,
            };
            matches.then(|| viewer.clone())
        });
        if let Some(viewer) = found {
            return viewer.update(cx, |v, cx| match target {
                StopTarget::Combine(owner) => v.cancel_combine_for_owner(owner, cx),
                StopTarget::Export(_) => {
                    v.cancel_export(cx);
                    true
                }
                StopTarget::Engine => false,
            });
        }
    }
    false
}

/// What the sampler needs from the UI thread, and the paths of the open files.
///
/// Call it outside `update_window`: it reads every window's `Workspace`.
fn collect_sampling_inputs(
    cx: &App,
    self_viewer: Option<(gpui::EntityId, Option<crate::viewport::TaskManagerDocInfo>)>,
) -> (
    Vec<RowDescriptor>,
    Vec<UserJobDescriptor>,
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
    let mut combine_by_owner: BTreeMap<u64, String> = BTreeMap::new();
    let mut total_page_cpu = 0u64;
    let mut total_thumb_cpu = 0u64;
    let mut total_preview_ram = 0u64;
    let mut total_preview_ram_cap = 0u64;
    let mut total_preview_disk = 0u64;

    for ws_handle in &workspaces {
        let Ok(ws) = ws_handle.read(cx) else { continue };
        let (_, tabs) = ws.agent_tabs();
        for (_, _, _, viewer) in tabs {
            if self_viewer
                .as_ref()
                .is_none_or(|(id, _)| viewer.entity_id() != *id)
                && let Some((owner, name)) = viewer.read(cx).combine_job_info(strings)
            {
                combine_by_owner.entry(owner).or_insert(name);
            }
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

    // 3. Active background jobs: user jobs go to "Your jobs"; internal jobs stay in the table.
    let doc_names_by_key: BTreeMap<u64, String> = docs_by_key
        .iter()
        .map(|(&key, agg)| (key, agg.doc.name.clone()))
        .collect();
    let user_jobs = if let Some(supervisor) = jobs::existing_app() {
        let (user_jobs, internal_rows) = partition_job_summaries(
            supervisor.active_jobs(),
            &doc_names_by_key,
            &combine_by_owner,
            strings,
        );
        descriptors.extend(internal_rows);
        user_jobs
    } else {
        Vec::new()
    };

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

    (descriptors, user_jobs, caches, report_ctx, open_files)
}

impl Viewer {
    pub(crate) fn is_task_manager_page(&self) -> bool {
        self.controls.task_manager_page.is_some()
    }

    pub(crate) fn pause_task_manager_sampling(&mut self) {
        if let Some(page) = self.controls.task_manager_page.as_mut() {
            page.snapshot.cancel_pending();
        }
    }

    pub(crate) fn open_task_manager_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.combine_busy() {
            return;
        }
        self.close_menu(window, cx);
        self.commit_inline_editors(window, cx);
        self.controls.settings_page = None;
        self.controls.combine_page = None;
        if self.controls.task_manager_page.is_none() {
            self.controls.task_manager_page = Some(TaskManagerPage::default());
        }
        cx.notify();
    }

    pub(super) fn close_task_manager_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.controls.task_manager_page.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    /// Asks for the next sample. Drawing the page calls it, so each sample needs a frame of the last.
    fn request_task_manager_sample(&mut self, immediate: bool, cx: &mut Context<Self>) {
        let Some(page) = self.controls.task_manager_page.as_mut() else {
            return;
        };
        if !self.pane_visible || page.snapshot.is_waiting() {
            return;
        }
        let delay = (!immediate && page.snapshot.shown().is_some()).then_some(SAMPLE_INTERVAL);
        page.next_sample_key = page.next_sample_key.wrapping_add(1);
        let key = page.next_sample_key;
        page.snapshot.load_staged(
            key,
            delay,
            None,
            cx,
            |viewer| {
                viewer
                    .controls
                    .task_manager_page
                    .as_mut()
                    .map(|p| &mut p.snapshot)
            },
            |viewer, _, cx| {
                let self_info = (cx.entity_id(), viewer.task_manager_doc_info(cx));
                let (descriptors, user_jobs, caches, report_context, files) =
                    collect_sampling_inputs(cx, Some(self_info));
                let Some(page) = viewer.controls.task_manager_page.as_mut() else {
                    return crate::ui::kept::Stage::Cancel;
                };
                let sampler = std::mem::take(&mut page.sampler);
                crate::ui::kept::Stage::Read((
                    sampler,
                    descriptors,
                    user_jobs,
                    caches,
                    report_context,
                    files,
                ))
            },
            |(mut sampler, descriptors, user_jobs, caches, report_context, files)| {
                let snapshot = sampler.sample_with_jobs(descriptors, user_jobs, caches, &files);
                (sampler, report_context, snapshot)
            },
            |viewer, _, (sampler, report_context, mut snapshot), cx| {
                let strings = cx.global::<Settings>().active.strings.clone();
                let page = viewer.controls.task_manager_page.as_mut()?;
                page.sampler = sampler;
                page.report_context = report_context;
                // Keep stopping jobs non-clickable if this sample started before Stop was pressed.
                let live_ids: HashSet<u64> = snapshot
                    .jobs
                    .iter()
                    .map(|j| j.descriptor.job_id)
                    .chain(
                        snapshot
                            .rows
                            .iter()
                            .filter_map(|r| match r.descriptor.end_action {
                                Some(EndAction::CancelJob { job_id, .. }) => Some(job_id),
                                _ => None,
                            }),
                    )
                    .collect();
                page.stopping_jobs.retain(|id| live_ids.contains(id));
                if !page.stopping_jobs.is_empty() {
                    let stopping = strings.text("taskManager.jobStopping").to_owned();
                    for job in &mut snapshot.jobs {
                        if page.stopping_jobs.contains(&job.descriptor.job_id) {
                            job.descriptor.can_stop = false;
                            job.descriptor.status = stopping.clone();
                            job.descriptor.fraction = None;
                        }
                    }
                    for row in &mut snapshot.rows {
                        if let Some(EndAction::CancelJob { job_id, .. }) = row.descriptor.end_action
                            && page.stopping_jobs.contains(&job_id)
                        {
                            row.descriptor.can_end = false;
                            row.descriptor.activity = stopping.clone();
                        }
                    }
                }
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
                let strings = cx.global::<Settings>().active.strings.clone();
                let Some(page) = self.controls.task_manager_page.as_mut() else {
                    return false;
                };
                let Some(snapshot) = page.snapshot.shown() else {
                    return false;
                };
                let table_rows = snapshot.process_rows(strings.text("taskManager.jobSubtitle"));
                let ordered =
                    page.sort
                        .ordered_indices(&table_rows, Instant::now(), page.pointer_over_table);
                if ordered.is_empty() {
                    return false;
                }
                let current_pos = page.selected_row.as_deref().and_then(|sel| {
                    ordered
                        .iter()
                        .position(|&idx| table_rows[idx].descriptor.id == sel)
                });
                let next_pos = match (key, current_pos) {
                    ("down", None) => 0,
                    ("down", Some(i)) => (i + 1).min(ordered.len() - 1),
                    ("up", None) => ordered.len() - 1,
                    ("up", Some(i)) => i.saturating_sub(1),
                    _ => 0,
                };
                page.selected_row = Some(table_rows[ordered[next_pos]].descriptor.id.clone());
                cx.notify();
                true
            }
            _ => false,
        }
    }

    fn focus_job_tab(&mut self, owner: jobs::OwnerId, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        // Deferred: this window's `Workspace` is borrowed until the click ends.
        cx.defer(move |cx| {
            let target = all_workspaces(cx).into_iter().find_map(|workspace| {
                let ws = workspace.read(cx).ok()?;
                let tab = ws
                    .agent_tabs()
                    .1
                    .into_iter()
                    .find_map(|(tab_id, _, _, viewer)| {
                        let v = viewer.read(cx);
                        let matches_doc = v
                            .task_manager_doc_info(cx)
                            .is_some_and(|info| info.document_key == owner);
                        let matches_combine = v.combine_job_owner() == Some(owner);
                        (matches_doc || matches_combine).then(|| tab_id.clone())
                    })?;
                Some((workspace, tab))
            });
            if let Some((workspace, tab)) = target {
                let _ = workspace.update(cx, |ws, window, cx| {
                    window.activate_window();
                    ws.activate_tab(&tab, window, cx);
                });
            } else {
                // Tab closed or job finished between samples: refresh Task Manager promptly.
                let _ = this.update(cx, |viewer, cx| {
                    if let Some(page) = viewer.controls.task_manager_page.as_mut() {
                        page.snapshot.cancel_pending();
                    }
                    viewer.request_task_manager_sample(true, cx);
                    cx.notify();
                });
            }
        });
    }

    fn execute_end_action(&mut self, action: EndAction, cx: &mut Context<Self>) {
        match action {
            EndAction::RestartReader { document_key } => {
                // Deferred: this window's `Workspace` is borrowed until the click ends.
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
                    }
                });
            }
            EndAction::CancelJob { job_id, target } => {
                let strings = cx.global::<Settings>().active.strings.clone();
                if let Some(page) = self.controls.task_manager_page.as_mut() {
                    // Guard against repeated presses before the deferred check or next sample lands.
                    if !page.stopping_jobs.insert(job_id) {
                        return;
                    }
                }
                let stopped_engine = jobs::existing_app().is_some_and(|s| s.cancel(job_id));
                if stopped_engine && let Some(page) = self.controls.task_manager_page.as_mut() {
                    // Answer immediately in the same frame so Stop disables at once.
                    page.apply_stopping_state(job_id, &strings);
                }
                let this = cx.entity().downgrade();
                // Deferred: this window's `Workspace` is borrowed until the click ends.
                cx.defer(move |cx| {
                    let stopped_owner = stop_outer_run(target, cx);
                    let _ = this.update(cx, |viewer, cx| {
                        let strings = cx.global::<Settings>().active.strings.clone();
                        let Some(page) = viewer.controls.task_manager_page.as_mut() else {
                            return;
                        };
                        let target_id = format!("job:{job_id}");
                        if stopped_engine || stopped_owner {
                            page.apply_stopping_state(job_id, &strings);
                        } else {
                            // Never pretend to stop a job that has already finished.
                            page.stopping_jobs.remove(&job_id);
                            if let Some(mut snap) = page.snapshot.shown().cloned() {
                                if let Some(pos) = snap
                                    .jobs
                                    .iter()
                                    .position(|job| job.descriptor.job_id == job_id)
                                {
                                    let removed = snap.jobs.remove(pos);
                                    snap.total_memory_bytes = snap
                                        .total_memory_bytes
                                        .saturating_sub(removed.memory_bytes.unwrap_or(0));
                                    if let (Some(total), Some(cpu)) =
                                        (&mut snap.total_cpu_percent, removed.cpu_percent)
                                    {
                                        *total = (*total - cpu).max(0.0);
                                    }
                                    snap.total_process_count = snap
                                        .total_process_count
                                        .saturating_sub(removed.process_count);
                                }
                                if let Some(pos) = snap
                                    .rows
                                    .iter()
                                    .position(|row| row.descriptor.id == target_id)
                                {
                                    let removed = snap.rows.remove(pos);
                                    snap.total_memory_bytes = snap
                                        .total_memory_bytes
                                        .saturating_sub(removed.memory_bytes.unwrap_or(0));
                                    if let (Some(total), Some(cpu)) =
                                        (&mut snap.total_cpu_percent, removed.cpu_percent)
                                    {
                                        *total = (*total - cpu).max(0.0);
                                    }
                                }
                                page.next_sample_key = page.next_sample_key.wrapping_add(1);
                                page.snapshot.set_ready(page.next_sample_key, snap);
                            }
                            page.notice = Some((
                                strings.text("taskManager.jobAlreadyFinished").to_owned(),
                                Instant::now(),
                            ));
                        }
                        cx.notify();
                    });
                });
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
        self.request_task_manager_sample(false, cx);
        let dark = cx.global::<Settings>().active.dark;
        let strings = cx.global::<Settings>().active.strings.clone();
        let pane_width = self.effective_pane_width(window);
        let hide_processor = pane_width < HIDE_PROCESSOR_WIDTH * scale;
        let narrow = pane_width < NARROW_LAYOUT_WIDTH * scale;
        let s = |v: f32| px(v * scale);
        let display_font = ui::display_font(cx);

        let now = Instant::now();
        let job_subtitle = strings.text("taskManager.jobSubtitle").to_owned();
        let (
            snapshot_opt,
            table_rows,
            ordered_indices,
            sort_col,
            sort_desc,
            pointer_over_table,
            selected_row,
            stopping_jobs,
            notice,
            scroll_handle,
            measured,
        ) = {
            let page = self
                .controls
                .task_manager_page
                .as_mut()
                .expect("task_manager_page present");
            let table_rows = page
                .snapshot
                .shown()
                .map(|snap| snap.process_rows(&job_subtitle))
                .unwrap_or_default();
            let ordered = if table_rows.is_empty() {
                Vec::new()
            } else {
                page.sort
                    .ordered_indices(&table_rows, now, page.pointer_over_table)
            };
            (
                page.snapshot.shown().cloned(),
                table_rows,
                ordered,
                page.sort.column,
                page.sort.descending,
                page.pointer_over_table,
                page.selected_row.clone(),
                page.stopping_jobs.clone(),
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

        // Header: display title + Free memory + Copy report (two plain buttons; no subtitle).
        let free_label = text(cx, "taskManager.freeMemory");
        let copy_label = text(cx, "taskManager.copyReport");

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
            .border_color(theme.strong_border)
            .bg(theme.chrome)
            .text_color(theme.text)
            .text_size(s(tokens::FONT_SIZE_XS))
            .font_weight(FontWeight::MEDIUM)
            .flex()
            .items_center()
            .gap(s(6.0))
            .control_states(theme.raised, false)
            .child(svg().path("ph:copy").size(s(14.0)).text_color(theme.muted))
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
                                .debug_selector(|| "tm-status-notice".into())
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

        // Section 1: "Your jobs" (user-started long jobs, shown apart from internal processes).
        let jobs_section_header = div()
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
                    .child(text(cx, "taskManager.sectionYourJobs").to_uppercase()),
            );

        let mut jobs_card = div()
            .id("tm-jobs-section")
            .debug_selector(|| "tm-jobs-section".into())
            .role(Role::List)
            .aria_label(text(cx, "taskManager.sectionYourJobs"))
            .w_full()
            .rounded(s(tokens::RADIUS))
            .border_1()
            .border_color(theme.border)
            .bg(theme.chrome)
            .overflow_hidden()
            .flex()
            .flex_col();

        let active_user_jobs: &[UserJobSample] = snapshot_opt
            .as_ref()
            .map(|snap| snap.jobs.as_slice())
            .unwrap_or(&[]);

        if active_user_jobs.is_empty() {
            jobs_card = jobs_card.child(
                div()
                    .id("tm-jobs-empty")
                    .debug_selector(|| "tm-jobs-empty".into())
                    .px(s(14.0))
                    .py(s(14.0))
                    .text_size(s(tokens::FONT_SIZE_XS))
                    .text_color(theme.muted)
                    .child(text(cx, "taskManager.noJobsRunning")),
            );
        } else {
            let stop_label = text(cx, "taskManager.jobStop");
            let danger_bg = theme.error.opacity(if dark { 0.16 } else { 0.08 });
            for (idx, sample) in active_user_jobs.iter().enumerate() {
                let job = &sample.descriptor;
                let job_id = job.job_id;
                let owner = job.owner;
                let icon = row_icon(job.kind);
                let display_name = job.document_name.clone();
                let target_title = display_name
                    .as_deref()
                    .map(|name| format!("{}: {name}", job.label))
                    .unwrap_or_else(|| job.label.clone());

                let name_el: Option<AnyElement> = display_name.map(|name| {
                    let base = div()
                        .min_w(px(0.))
                        .text_size(s(tokens::FONT_SIZE_SM - 0.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.strong)
                        .whitespace_normal()
                        .line_clamp(2)
                        .child(name.clone());
                    if job.has_tab {
                        let open_id = SharedString::from(format!("tm-job-open-{job_id}"));
                        let open_tip = fill_placeholders(
                            strings.text("taskManager.jobOpenTab"),
                            &[("name", name)],
                        );
                        div()
                            .id(open_id.clone())
                            .debug_selector(move || open_id.to_string())
                            .role(Role::Button)
                            .aria_label(open_tip.clone())
                            .keyboard_control(theme)
                            .rounded(s(3.0))
                            .max_w_full()
                            .control_states(theme.row, false)
                            .hover(move |st| st.text_color(theme.primary))
                            .child(base)
                            .app_tooltip(SharedString::from(open_tip), "")
                            .on_click(cx.listener(move |viewer, _, _, cx| {
                                viewer.focus_job_tab(owner, cx);
                            }))
                            .into_any_element()
                    } else {
                        base.into_any_element()
                    }
                });

                let label_el: AnyElement = if name_el.is_none() && job.has_tab {
                    let open_id = SharedString::from(format!("tm-job-open-{job_id}"));
                    let open_tip = fill_placeholders(
                        strings.text("taskManager.jobOpenTab"),
                        &[("name", job.label.clone())],
                    );
                    div()
                        .id(open_id.clone())
                        .debug_selector(move || open_id.to_string())
                        .role(Role::Button)
                        .aria_label(open_tip.clone())
                        .keyboard_control(theme)
                        .rounded(s(3.0))
                        .text_size(s(tokens::FONT_SIZE_SM - 0.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.strong)
                        .control_states(theme.row, false)
                        .hover(move |st| st.text_color(theme.primary))
                        .child(job.label.clone())
                        .app_tooltip(SharedString::from(open_tip), "")
                        .on_click(cx.listener(move |viewer, _, _, cx| {
                            viewer.focus_job_tab(owner, cx);
                        }))
                        .into_any_element()
                } else {
                    div()
                        .text_size(s(tokens::FONT_SIZE_XS))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.muted)
                        .child(job.label.clone())
                        .into_any_element()
                };

                let stop_id = SharedString::from(format!("tm-job-stop-{job_id}"));
                let enabled = job.can_stop && !stopping_jobs.contains(&job_id);
                let mut stop_btn = div()
                    .id(stop_id.clone())
                    .debug_selector(move || stop_id.to_string())
                    .role(Role::Button)
                    .aria_label(format!("{stop_label}: {target_title}"))
                    .when(enabled, |b| b.keyboard_control(theme))
                    .h(s(28.0))
                    .px(s(12.0))
                    .flex_shrink_0()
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
                        b.hover(move |st| {
                            st.bg(danger_bg)
                                .border_color(theme.error)
                                .text_color(theme.error)
                        })
                    })
                    .child(stop_label.clone());
                if enabled {
                    let target = job.target;
                    stop_btn =
                        stop_btn.on_click(cx.listener(move |viewer, event: &ClickEvent, _, cx| {
                            if event.click_count() < 2 {
                                viewer.execute_end_action(
                                    EndAction::CancelJob { job_id, target },
                                    cx,
                                );
                            }
                        }));
                } else {
                    stop_btn = stop_btn
                        .opacity(tokens::OPACITY_DISABLED)
                        .a11y_synthetic_children(|tree| tree.parent_node().set_disabled());
                }

                let row_id = SharedString::from(format!("tm-job-row-{job_id}"));
                let status_id = SharedString::from(format!("tm-job-status-{job_id}"));
                let metrics_id = SharedString::from(format!("tm-job-metrics-{job_id}"));
                let metrics_text = match (sample.memory_bytes, sample.cpu_percent) {
                    (Some(mem), Some(cpu)) => Some(format!(
                        "{} · {}",
                        strings.format_bytes(mem),
                        strings.format_percent_fixed(cpu, 1)
                    )),
                    (Some(mem), None) => Some(strings.format_bytes(mem)),
                    (None, Some(cpu)) => Some(strings.format_percent_fixed(cpu, 1)),
                    (None, None) => None,
                };
                let job_row = div()
                    .id(row_id.clone())
                    .debug_selector(move || row_id.to_string())
                    .role(Role::ListItem)
                    .aria_label(format!("{target_title}, {}", job.status))
                    .w_full()
                    .flex()
                    .items_start()
                    .gap(s(12.0))
                    .px(s(14.0))
                    .py(s(12.0))
                    .when(idx > 0, |el| el.border_t_1().border_color(theme.border))
                    .child(
                        svg()
                            .path(icon)
                            .size(s(16.0))
                            .mt(s(2.0))
                            .flex_shrink_0()
                            .text_color(theme.primary),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .gap(s(4.0))
                            .child(label_el)
                            .children(name_el)
                            .child(
                                div().pt(s(2.0)).child(
                                    ProgressBar::new(
                                        SharedString::from(format!("tm-job-bar-{job_id}")),
                                        SharedString::from(target_title),
                                    )
                                    .value(job.fraction),
                                ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .justify_between()
                                    .gap(s(8.0))
                                    .child(
                                        div()
                                            .id(status_id.clone())
                                            .debug_selector(move || status_id.to_string())
                                            .text_size(s(tokens::FONT_SIZE_XS))
                                            .text_color(theme.muted)
                                            .child(job.status.clone()),
                                    )
                                    .when_some(metrics_text, |el, metrics| {
                                        el.child(
                                            div()
                                                .id(metrics_id.clone())
                                                .debug_selector(move || metrics_id.to_string())
                                                .font_family(tokens::FONT_MONO[0])
                                                .text_size(s(tokens::FONT_SIZE_XS))
                                                .text_color(theme.muted)
                                                .child(metrics),
                                        )
                                    }),
                            ),
                    )
                    .child(stop_btn);
                jobs_card = jobs_card.child(job_row);
            }
        }

        // Fixed numeric + action column widths so live values never shift layout.
        let mem_col_w = s(if narrow { 90.0 } else { 112.0 });
        let cpu_col_w = s(104.0);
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
                    let strings = cx.global::<Settings>().active.strings.clone();
                    if let Some(page) = viewer.controls.task_manager_page.as_mut()
                        && let Some(snap) = page.snapshot.shown()
                    {
                        let rows = snap.process_rows(strings.text("taskManager.jobSubtitle"));
                        page.sort.toggle_column(col, Instant::now(), &rows);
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
            .child(
                div()
                    .debug_selector(|| "tm-col-task".into())
                    .flex_1()
                    .min_w(px(0.))
                    .child(make_sort_btn(
                        "tm-sort-task",
                        text(cx, "taskManager.columnTask"),
                        SortColumn::Name,
                        false,
                        cx,
                    )),
            )
            .child(
                div()
                    .debug_selector(|| "tm-col-memory".into())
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
            .when(!hide_processor, |el| {
                el.child(
                    div()
                        .debug_selector(|| "tm-col-processor".into())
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
            })
            .when(!narrow, |el| {
                el.child(
                    div()
                        .debug_selector(|| "tm-col-activity".into())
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
            .aria_label(text(cx, "taskManager.sectionMemoryAndProcessor"))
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

        if !table_rows.is_empty() {
            for (display_idx, &row_idx) in ordered_indices.iter().enumerate() {
                let row: &RowSample = &table_rows[row_idx];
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
                                    b.control_states(theme.row, false)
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
                                // The rows can move under the pointer between two quick clicks.
                                if event.click_count() < 2 {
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
                    .id(row_el_id.clone())
                    .debug_selector(move || row_el_id.to_string())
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
                    .when(!hide_processor, |el| {
                        el.child(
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
                    })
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

        // Pinned Total footer row (counts every process including running user jobs).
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
            .when(!hide_processor, |el| {
                el.child(
                    div()
                        .w(cpu_col_w)
                        .flex_shrink_0()
                        .flex()
                        .justify_end()
                        .font_family(tokens::FONT_MONO[0])
                        .child(total_cpu_text),
                )
            })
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
            .mt(s(18.0))
            .mb(s(8.0))
            .child(
                div()
                    .text_size(s(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.dimmed)
                    .child(text(cx, "taskManager.sectionMemoryAndProcessor").to_uppercase()),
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
                el.child(jobs_section_header)
                    .child(jobs_card)
                    .child(section_header)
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
            "taskManager.sectionYourJobs",
            "taskManager.sectionMemoryAndProcessor",
            "taskManager.noJobsRunning",
            "taskManager.jobStop",
            "taskManager.jobWaiting",
            "taskManager.jobAlreadyFinished",
            "taskManager.jobOpenTab",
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
            for plural_key in [
                "taskManager.jobPagesProgress",
                "taskManager.jobFilesProgress",
            ] {
                let sample = strings.count(plural_key, 500).replace("{completed}", "40");
                assert!(
                    sample != plural_key && !sample.contains('{') && sample.contains("40"),
                    "{code}.{plural_key}: {sample:?}"
                );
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
                let page = v.controls.task_manager_page.as_ref().unwrap();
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

        cx.update(|_, cx| {
            viewer.update(cx, |v, cx| {
                v.set_pane_visible(true);
                cx.notify();
            });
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
            v.controls
                .task_manager_page
                .as_ref()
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

    #[test]
    fn user_jobs_partition_from_internal_jobs_and_format_pages_files_eta_and_waiting() {
        let strings = Strings::default();
        let mut open_docs = BTreeMap::new();
        open_docs.insert(10, "Archival Volume 1924.pdf".to_owned());
        let mut open_combines = BTreeMap::new();
        open_combines.insert(20, "scan-01.png · 5 files".to_owned());

        let summary =
            |id, owner, kind: &str, user_job: Option<jobs::UserJobKind>, phase| jobs::JobSummary {
                id,
                owner,
                kind: kind.into(),
                user_job,
                input: Some(PathBuf::from("/docs/fallback.pdf")),
                display_name: None,
                names: Vec::new(),
                detail: None,
                phase,
                engine_pid: Some(1000 + id as u32),
                progress: None,
                input_pages: None,
                writing: false,
                left: None,
            };

        let mut ocr = summary(
            1,
            10,
            "ocr",
            Some(jobs::UserJobKind::Ocr),
            jobs::Phase::Running,
        );
        ocr.progress = Some((40, 500));
        ocr.left = Some(12 * 60);

        let mut queued = summary(
            2,
            10,
            "scan-detect",
            Some(jobs::UserJobKind::ScanCleanup),
            jobs::Phase::Queued,
        );
        queued.engine_pid = None;

        let mut stopping = summary(
            3,
            10,
            "optimize",
            Some(jobs::UserJobKind::Optimize),
            jobs::Phase::Stopping,
        );
        stopping.progress = Some((10, 24));

        let mut optimize = summary(
            4,
            10,
            "optimize",
            Some(jobs::UserJobKind::Optimize),
            jobs::Phase::Running,
        );
        // Optimize reports `total = pages * 2 + 4` (10 pages => 24).
        optimize.progress = Some((12, 24));

        let mut tiff_export = summary(
            5,
            10,
            "image-export",
            Some(jobs::UserJobKind::Export(77)),
            jobs::Phase::Running,
        );
        tiff_export.detail = Some("multipage-tiff".into());
        tiff_export.progress = Some((6, 20));

        let mut combine_multi = summary(
            6,
            20,
            "images-to-pdf",
            Some(jobs::UserJobKind::Combine),
            jobs::Phase::Running,
        );
        combine_multi.progress = Some((2, 5));

        let mut combine_single = summary(
            7,
            20,
            "images-to-pdf",
            Some(jobs::UserJobKind::Combine),
            jobs::Phase::Running,
        );
        combine_single.progress = Some((0, 1));
        combine_single.input_pages = Some((412, 2280));

        let mut combine_writing = summary(
            8,
            20,
            "images-to-pdf",
            Some(jobs::UserJobKind::Combine),
            jobs::Phase::Running,
        );
        combine_writing.progress = Some((1, 1));
        combine_writing.writing = true;

        // Internal small work (annotation read, DjVu size estimate, print extractPages,
        // OCR preflight, lossless rewrite) MUST stay out of "Your jobs".
        let mut internal_read = summary(9, 10, "pdf-operation", None, jobs::Phase::Running);
        internal_read.detail = Some("readAnnotations".into());
        internal_read.progress = Some((1, 4));
        let djvu_estimate = summary(10, 10, "djvu-to-pdf", None, jobs::Phase::Running);
        let mut print_prep = summary(11, 10, "pdf-operation", None, jobs::Phase::Running);
        print_prep.detail = Some("extractPages".into());
        let ocr_preflight = summary(12, 10, "ocr", None, jobs::Phase::Running);

        let (user_jobs, internal_rows) = partition_job_summaries(
            vec![
                ocr,
                queued,
                stopping,
                optimize,
                tiff_export,
                combine_multi,
                combine_single,
                combine_writing,
                internal_read,
                djvu_estimate,
                print_prep,
                ocr_preflight,
            ],
            &open_docs,
            &open_combines,
            &strings,
        );

        assert_eq!(user_jobs.len(), 8);
        assert_eq!(internal_rows.len(), 4);
        assert_eq!(internal_rows[0].kind, ProcessKind::DocumentReadJob);

        assert_eq!(
            user_jobs[0].document_name.as_deref(),
            Some("Archival Volume 1924.pdf")
        );
        assert!(user_jobs[0].has_tab);
        assert_eq!(user_jobs[0].status, "40 of 500 pages · about 12 min left");
        assert!((user_jobs[0].fraction.unwrap() - 0.08).abs() < 0.001);
        assert!(user_jobs[0].can_stop);

        assert_eq!(user_jobs[1].status, "Waiting");
        assert_eq!(user_jobs[1].fraction, Some(0.0));
        assert!(user_jobs[1].can_stop);

        assert_eq!(user_jobs[2].status, "Stopping…");
        assert!(!user_jobs[2].can_stop);

        assert_eq!(user_jobs[3].status, "6 of 10 pages");
        assert_eq!(user_jobs[4].target, StopTarget::Export(77));
        assert_eq!(user_jobs[4].status, "3 of 10 pages");
        assert_eq!(
            user_jobs[5].document_name.as_deref(),
            Some("scan-01.png · 5 files")
        );
        assert!(user_jobs[5].has_tab);
        assert_eq!(user_jobs[5].status, "2 of 5 files");
        assert_eq!(user_jobs[6].status, "412 of 2,280 pages");
        assert_eq!(user_jobs[7].status, "Writing the PDF…");
        assert_eq!(user_jobs[7].fraction, Some(1.0));
    }

    #[gpui::test]
    fn processor_column_hides_under_900px_and_gives_names_its_space(cx: &mut TestAppContext) {
        install_test_app(cx);
        let handle = cx.open_window(size(px(900.), px(640.)), |window, cx| {
            Viewer::new(test_options(), "tm-responsive".into(), window, cx)
        });
        let viewer = handle.entity(cx).unwrap();
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.update(|window, cx| {
            viewer.update(cx, |v, cx| v.open_task_manager_page(window, cx));
        });
        cx.run_until_parked();
        cx.refresh().unwrap();

        // At 900 px: Processor and Activity are both visible.
        assert!(cx.debug_bounds("tm-col-processor").is_some());
        assert!(cx.debug_bounds("tm-col-activity").is_some());
        let task_at_900 = cx.debug_bounds("tm-col-task").unwrap().size.width;
        let cpu_width = cx.debug_bounds("tm-col-processor").unwrap().size.width;

        // At 899 px (< 900 px): Processor hides first, Activity stays, and Task widens by its space.
        cx.simulate_resize(size(px(899.), px(640.)));
        cx.refresh().unwrap();
        assert!(cx.debug_bounds("tm-col-processor").is_none());
        assert!(cx.debug_bounds("tm-col-activity").is_some());
        let task_at_899 = cx.debug_bounds("tm-col-task").unwrap().size.width;
        assert!(
            task_at_899 >= task_at_900 + cpu_width - px(4.),
            "Task column must reclaim Processor width: {task_at_900:?} -> {task_at_899:?} (cpu={cpu_width:?})"
        );

        // At 560 px (< 640 px): Activity hides too.
        cx.simulate_resize(size(px(560.), px(640.)));
        cx.refresh().unwrap();
        assert!(cx.debug_bounds("tm-col-processor").is_none());
        assert!(cx.debug_bounds("tm-col-activity").is_none());
    }

    #[gpui::test]
    fn your_jobs_renders_above_table_and_clicking_name_goes_to_its_tab(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let doc_path = dir.path().join("Long_Volume_1924.pdf");
        std::fs::write(&doc_path, b"%PDF-1.4\n").unwrap();

        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            crate::application::install_test_workspace(cx);
            let options = test_options();
            session::install(
                None,
                None,
                crate::workspace::recent::Recent::load(None, false).unwrap(),
                options.clone(),
                (900.0, 680.0),
                cx,
            );
            let page = crate::layout::PageBox {
                view_box: [0.0, 0.0, 595.0, 842.0],
                rotation: 0,
                user_unit: 1.0,
            };
            let opened = cx
                .global::<session::Session>()
                .readers
                .inert_pdf(doc_path.clone(), page);
            let seed_doc = crate::workspace::window::Seed::opened(Ok(opened));
            let seed_tm = crate::workspace::window::Seed::blank();
            crate::workspace::window::open(options, vec![seed_doc, seed_tm], None, cx);
        });
        cx.run_until_parked();
        let ws_handle = cx.read(|cx| session::workspaces(cx)[0]);
        let (doc_tab, doc_key, tm_viewer) = ws_handle
            .update(cx, |w, window, cx| {
                let tabs = w.agent_tabs().1;
                let doc_tab = tabs[0].0.clone();
                let tm_tab = tabs[1].0.clone();
                let doc_viewer = tabs[0].3.clone();
                let tm_viewer = tabs[1].3.clone();
                let doc_key = doc_viewer
                    .read(cx)
                    .task_manager_doc_info(cx)
                    .unwrap()
                    .document_key;
                w.activate_tab(&tm_tab, window, cx);
                tm_viewer.update(cx, |v, cx| v.open_task_manager_page(window, cx));
                (doc_tab, doc_key, tm_viewer)
            })
            .unwrap();
        let mut cx = VisualTestContext::from_window(ws_handle.window(), cx);
        cx.run_until_parked();
        cx.refresh().unwrap();

        // Empty state first: "Your jobs" sits above "Memory and processor".
        let jobs_box = cx.debug_bounds("tm-jobs-section").unwrap();
        let table_box = cx.debug_bounds("tm-table").unwrap();
        assert!(cx.debug_bounds("tm-jobs-empty").is_some());
        assert!(jobs_box.bottom() < table_box.top());

        // Inject a snapshot with one active user job owned by the document tab.
        cx.update(|_, cx| {
            tm_viewer.update(cx, |v, cx| {
                let page = v.controls.task_manager_page.as_mut().unwrap();
                let mut snap = page.snapshot.shown().cloned().unwrap();
                snap.jobs = vec![UserJobSample {
                    descriptor: UserJobDescriptor {
                        id: "job:42".into(),
                        job_id: 42,
                        target: StopTarget::Engine,
                        owner: doc_key,
                        kind: ProcessKind::OcrJob,
                        label: "Text recognition".into(),
                        document_name: Some("Long_Volume_1924.pdf".into()),
                        has_tab: true,
                        status: "40 of 500 pages · about 12 min left".into(),
                        fraction: Some(0.08),
                        root_pid: None,
                        can_stop: true,
                    },
                    memory_bytes: Some(256 * 1024 * 1024),
                    cpu_percent: Some(142.5),
                    process_count: 1,
                }];
                snap.total_memory_bytes += 256 * 1024 * 1024;
                snap.total_process_count += 1;
                page.snapshot.set_ready(page.next_sample_key, snap);
                cx.notify();
            });
        });
        cx.refresh().unwrap();

        assert!(cx.debug_bounds("tm-jobs-empty").is_none());
        let open_btn = cx.debug_bounds("tm-job-open-42").unwrap();
        assert!(cx.debug_bounds("tm-job-status-42").is_some());
        assert!(cx.debug_bounds("tm-job-metrics-42").is_some());
        assert!(cx.debug_bounds("tm-row-job:42").is_some());
        assert!(cx.debug_bounds("tm-job-stop-42").is_some());
        let jobs_box = cx.debug_bounds("tm-jobs-section").unwrap();
        let table_box = cx.debug_bounds("tm-table").unwrap();
        assert!(jobs_box.bottom() < table_box.top());

        // Clicking the file name switches directly to that document's tab.
        cx.simulate_click(open_btn.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        let active_tab = ws_handle
            .update(&mut cx, |w, _, _| w.agent_tabs().0.cloned())
            .unwrap();
        assert_eq!(active_tab.as_deref(), Some(doc_tab.as_str()));
    }

    #[gpui::test]
    fn stop_after_job_ended_reports_already_finished_and_stops_uncommitted_combine(
        cx: &mut TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("scan.png");
        std::fs::write(&input, b"png").unwrap();

        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            crate::application::install_test_workspace(cx);
            let options = test_options();
            session::install(
                None,
                None,
                crate::workspace::recent::Recent::load(None, false).unwrap(),
                options.clone(),
                (900.0, 680.0),
                cx,
            );
            let seed_combine = crate::workspace::window::Seed::blank();
            let seed_tm = crate::workspace::window::Seed::blank();
            crate::workspace::window::open(options, vec![seed_combine, seed_tm], None, cx);
        });
        cx.run_until_parked();

        let ws_handle = cx.read(|cx| session::workspaces(cx)[0]);
        let combine_stop = jobs::Stop::default();
        let (combine_viewer, tm_viewer, combine_owner) = ws_handle
            .update(cx, |w, window, cx| {
                let tabs = w.agent_tabs().1;
                let combine_viewer = tabs[0].3.clone();
                let tm_tab = tabs[1].0.clone();
                let tm_viewer = tabs[1].3.clone();
                combine_viewer.update(cx, |v, cx| {
                    v.open_combine_page(window, cx);
                    v.queue_combine_for_test(vec![input.clone()], cx);
                    v.run_combine_for_test(combine_stop.clone());
                });
                let owner = combine_viewer.read(cx).combine_job_owner().unwrap();
                w.activate_tab(&tm_tab, window, cx);
                tm_viewer.update(cx, |v, cx| v.open_task_manager_page(window, cx));
                (combine_viewer, tm_viewer, owner)
            })
            .unwrap();
        let mut cx = VisualTestContext::from_window(ws_handle.window(), cx);
        cx.run_until_parked();
        cx.refresh().unwrap();

        // Case 1: Stop clicked after a job already finished (no engine job and no active owner).
        cx.update(|_, cx| {
            tm_viewer.update(cx, |v, cx| {
                let page = v.controls.task_manager_page.as_mut().unwrap();
                let mut snap = page.snapshot.shown().cloned().unwrap();
                snap.jobs = vec![UserJobSample {
                    descriptor: UserJobDescriptor {
                        id: "job:901".into(),
                        job_id: 901,
                        target: StopTarget::Engine,
                        owner: 99999,
                        kind: ProcessKind::OcrJob,
                        label: "Text recognition".into(),
                        document_name: Some("Finished.pdf".into()),
                        has_tab: false,
                        status: "99 of 100 pages".into(),
                        fraction: Some(0.99),
                        root_pid: None,
                        can_stop: true,
                    },
                    memory_bytes: None,
                    cpu_percent: None,
                    process_count: 0,
                }];
                page.snapshot.set_ready(page.next_sample_key, snap);
                cx.notify();
            });
        });
        cx.refresh().unwrap();

        let finished_stop = cx.debug_bounds("tm-job-stop-901").unwrap();
        cx.simulate_click(finished_stop.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        cx.refresh().unwrap();

        assert!(
            cx.debug_bounds("tm-job-row-901").is_none(),
            "stale ended job row must disappear instead of pretending to stop"
        );
        assert!(cx.debug_bounds("tm-status-notice").is_some());
        let notice = tm_viewer.read_with(&cx, |v, _| {
            v.controls
                .task_manager_page
                .as_ref()
                .and_then(|p| p.current_notice())
                .map(str::to_owned)
        });
        assert_eq!(notice.as_deref(), Some("This job has already finished."));

        // Case 2: Engine job already exited, but Combine has not committed yet (still verifying/adopting).
        // Task Manager Stop must set Combine's Stop so the result will not open.
        cx.update(|_, cx| {
            tm_viewer.update(cx, |v, cx| {
                let page = v.controls.task_manager_page.as_mut().unwrap();
                page.notice = None;
                let mut snap = page.snapshot.shown().cloned().unwrap();
                snap.jobs = vec![UserJobSample {
                    descriptor: UserJobDescriptor {
                        id: "job:902".into(),
                        job_id: 902,
                        target: StopTarget::Combine(combine_owner),
                        owner: combine_owner,
                        kind: ProcessKind::CombineJob,
                        label: "Combine files".into(),
                        document_name: Some("scan.png".into()),
                        has_tab: true,
                        status: "1 of 1 file".into(),
                        fraction: Some(1.0),
                        root_pid: None,
                        can_stop: true,
                    },
                    memory_bytes: None,
                    cpu_percent: None,
                    process_count: 0,
                }];
                page.snapshot.set_ready(page.next_sample_key, snap);
                cx.notify();
            });
        });
        cx.refresh().unwrap();

        let combine_stop_btn = cx.debug_bounds("tm-job-stop-902").unwrap();
        cx.simulate_click(combine_stop_btn.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        cx.refresh().unwrap();

        assert!(
            combine_stop.stopped(),
            "Task Manager Stop must cancel an uncommitted Combine run"
        );
        assert!(
            !combine_viewer.read_with(&cx, |v, _| v.combine_running()),
            "Combine page must no longer be running after Task Manager Stop"
        );
        let status = tm_viewer.read_with(&cx, |v, _| {
            let page = v.controls.task_manager_page.as_ref().unwrap();
            (
                page.current_notice().map(str::to_owned),
                page.snapshot
                    .shown()
                    .and_then(|s| s.jobs.iter().find(|j| j.descriptor.job_id == 902))
                    .map(|j| (j.descriptor.can_stop, j.descriptor.status.clone())),
            )
        });
        assert_eq!(status.0, None);
        assert_eq!(status.1, Some((false, "Stopping…".into())));

        // Pressing Stop a second time on the same stopping job is ignored (never fires twice).
        cx.simulate_click(combine_stop_btn.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        cx.refresh().unwrap();
        assert_eq!(
            tm_viewer.read_with(&cx, |v, _| {
                v.controls
                    .task_manager_page
                    .as_ref()
                    .and_then(|p| p.current_notice())
                    .map(str::to_owned)
            }),
            None
        );

        // Case 3: Clicking Stop on an already-committed/finished Combine reports already finished
        // without disturbing the Combine page's remaining state.
        cx.update(|_, cx| {
            tm_viewer.update(cx, |v, cx| {
                let page = v.controls.task_manager_page.as_mut().unwrap();
                let mut snap = page.snapshot.shown().cloned().unwrap();
                snap.jobs = vec![UserJobSample {
                    descriptor: UserJobDescriptor {
                        id: "job:903".into(),
                        job_id: 903,
                        target: StopTarget::Combine(combine_owner),
                        owner: combine_owner,
                        kind: ProcessKind::CombineJob,
                        label: "Combine files".into(),
                        document_name: Some("scan.png".into()),
                        has_tab: true,
                        status: "1 of 1 file".into(),
                        fraction: Some(1.0),
                        root_pid: None,
                        can_stop: true,
                    },
                    memory_bytes: None,
                    cpu_percent: None,
                    process_count: 0,
                }];
                page.snapshot.set_ready(page.next_sample_key, snap);
                cx.notify();
            });
        });
        cx.refresh().unwrap();

        let committed_stop_btn = cx.debug_bounds("tm-job-stop-903").unwrap();
        cx.simulate_click(committed_stop_btn.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        cx.refresh().unwrap();

        assert!(cx.debug_bounds("tm-job-row-903").is_none());
        let notice = tm_viewer.read_with(&cx, |v, _| {
            v.controls
                .task_manager_page
                .as_ref()
                .and_then(|p| p.current_notice())
                .map(str::to_owned)
        });
        assert_eq!(notice.as_deref(), Some("This job has already finished."));
        assert_eq!(
            combine_viewer.read_with(&cx, |v, _| v.combine_names_for_test()),
            vec!["scan.png"]
        );

        // The engine step disappeared. The same tab can already have a later export.
        let previous = jobs::Stop::default();
        let current = jobs::Stop::default();
        cx.update(|_, cx| {
            combine_viewer.update(cx, |v, _| v.set_engine_export_for_test(current.clone()));
        });
        for (id, run) in [(904, previous.run()), (905, current.run())] {
            cx.update(|_, cx| {
                tm_viewer.update(cx, |v, cx| {
                    let page = v.controls.task_manager_page.as_mut().unwrap();
                    page.notice = None;
                    let mut snap = page.snapshot.shown().cloned().unwrap();
                    snap.jobs = vec![UserJobSample {
                        descriptor: UserJobDescriptor {
                            id: format!("job:{id}"),
                            job_id: id,
                            owner: combine_owner,
                            target: StopTarget::Export(run),
                            kind: ProcessKind::ExportJob,
                            label: "Export".into(),
                            document_name: Some("scan.png".into()),
                            has_tab: true,
                            status: "1 of 1 page".into(),
                            fraction: Some(1.0),
                            root_pid: None,
                            can_stop: true,
                        },
                        memory_bytes: None,
                        cpu_percent: None,
                        process_count: 0,
                    }];
                    page.snapshot.set_ready(page.next_sample_key, snap);
                    cx.notify();
                });
            });
            cx.refresh().unwrap();
            let button = cx
                .debug_bounds(if id == 904 {
                    "tm-job-stop-904"
                } else {
                    "tm-job-stop-905"
                })
                .unwrap();
            cx.simulate_click(button.center(), gpui::Modifiers::none());
            cx.run_until_parked();
            assert_eq!(current.stopped(), run == current.run());
            let notice = tm_viewer.read_with(&cx, |v, _| {
                v.controls
                    .task_manager_page
                    .as_ref()
                    .unwrap()
                    .current_notice()
                    .map(str::to_owned)
            });
            assert_eq!(
                notice.as_deref(),
                (run == previous.run()).then_some("This job has already finished.")
            );
        }
    }
}
