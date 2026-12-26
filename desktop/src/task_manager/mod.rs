//! Task Manager sampling, stable sorting and the plain-text report. The page owns the `Sampler`
//! and calls it off the UI thread.

pub mod sys;

use crate::{bounded_command, ledger::Tier, shell::settings::PerformanceMode};
use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
    fmt::Write as _,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use sys::SystemSnapshot;

/// Minimum interval between automatic reorders while sorting by live numeric columns.
pub const REORDER_COOLDOWN: Duration = Duration::from_secs(3);

/// High-level category for a Task Manager table row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProcessKind {
    App,
    PageReader,
    OcrJob,
    ScanCleanupJob,
    OptimizeJob,
    ExportJob,
    CombineJob,
    DocumentReadJob,
    AssistantProgram,
    AssistantServer,
}

/// Only a unique run can be stopped after the sampled engine step has ended.
/// A document ID is suitable for navigation, never for cancelling an export.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopTarget {
    Engine,
    Combine(u64),
    Export(u64),
}

/// Safe action associated with the row's End/Restart button.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EndAction {
    /// Restarts the document's `evb-engine view` process at the same page and zoom.
    RestartReader { document_key: u64 },
    /// Cancels a background job via `jobs::Supervisor::cancel` and its logical owner if uncommitted.
    CancelJob { job_id: u64, target: StopTarget },
    /// Stops an assistant provider's process tree and keeps the chat.
    StopAssistantProgram(crate::assistant::chat::Key),
}

/// UI-thread descriptor handed to the off-thread sampler on each tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowDescriptor {
    /// Stable row identifier used to preserve row placement across ticks.
    pub id: String,
    pub kind: ProcessKind,
    /// The plain-word title without the document's name: the report prints it.
    pub label: String,
    /// Optional localized plain-word subtitle.
    pub subtitle: String,
    /// Optional document display name (kept separate so reports always omit it).
    pub document_name: Option<String>,
    /// Root OS PID for this row, or `None` for queued jobs and in-process servers.
    pub root_pid: Option<u32>,
    /// True for in-process subsystems (e.g. assistant servers) whose memory/CPU is already
    /// included in the `App` row.
    pub in_process: bool,
    /// Plain-word description of current work shown in the Activity column.
    pub activity: String,
    /// Strictly `false` for the main app, assistant servers, and anything that could lose edits.
    pub can_end: bool,
    pub end_action: Option<EndAction>,
}

impl RowDescriptor {
    /// The title on screen, which names the document.
    pub fn title(&self) -> String {
        match (&self.document_name, self.kind) {
            (Some(name), ProcessKind::PageReader) => name.clone(),
            (Some(name), _) => format!("{}: {name}", self.label),
            (None, _) => self.label.clone(),
        }
    }
}

/// Environment and document-aggregate metadata included in the plain-text diagnostic report.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReportContext {
    pub app_name: String,
    pub app_version: String,
    pub app_commit: String,
    pub screen_scale: f32,
    pub ui_scale: f32,
    pub gpu_device: Option<String>,
    pub gpu_driver: Option<String>,
    pub open_document_count: usize,
    pub open_document_pages: usize,
}

/// An engine that has not told its version by then is stuck.
const VERSION_LIMIT: Duration = Duration::from_secs(5);

/// What `evb-engine --version` prints. It is asked once, on a thread of its own, so that an
/// engine that does not answer cannot hold up the numbers.
#[derive(Default)]
struct EngineVersion {
    answer: Option<Arc<OnceLock<Option<String>>>>,
    #[cfg(test)]
    limit: Option<Duration>,
}

impl EngineVersion {
    /// The version, or `None` while the engine has not answered. The first call asks `engine`.
    fn known(&mut self, engine: impl FnOnce() -> Option<PathBuf>) -> Option<String> {
        let limit = self.limit();
        let answer = self.answer.get_or_insert_with(|| {
            let answer = Arc::new(OnceLock::new());
            if let Some(engine) = engine() {
                let told = answer.clone();
                std::thread::spawn(move || {
                    let version = probe_engine_version_within(&engine, limit)
                        .inspect_err(|error| {
                            crate::app_log::warn(&format!("engine version: {error}"))
                        })
                        .ok()
                        .flatten();
                    let _ = told.set(version);
                });
            }
            answer
        });
        answer.get().cloned().flatten()
    }

    fn limit(&self) -> Duration {
        #[cfg(test)]
        if let Some(limit) = self.limit {
            return limit;
        }
        VERSION_LIMIT
    }
}

fn probe_engine_version_within(engine: &Path, limit: Duration) -> Result<Option<String>, String> {
    let mut command = std::process::Command::new(engine);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(
        &mut command,
        windows_sys::Win32::System::Threading::CREATE_NO_WINDOW,
    );
    let output = bounded_command::output(command.arg("--version"), limit)?;
    if !output.status.success() {
        return Ok(None);
    }
    Ok(String::from_utf8(output.stdout).ok().and_then(|text| {
        let trimmed = text.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    }))
}

/// Reads the active graphics adapter and driver strings when reported by the platform window.
pub fn gpu_info(window: &gpui::Window) -> (Option<String>, Option<String>) {
    #[cfg(target_os = "macos")]
    {
        let _ = window;
        use objc2_metal::{MTLCopyAllDevices, MTLDevice};
        let device = MTLCopyAllDevices()
            .iter()
            .min_by_key(|device| (device.isRemovable(), !device.isLowPower()))
            .map(|device| device.name().to_string());
        (device, Some("Metal".into()))
    }
    #[cfg(not(target_os = "macos"))]
    {
        match window.gpu_specs() {
            Some(gpu) => {
                let device = (!gpu.device_name.trim().is_empty()).then_some(gpu.device_name);
                let driver = match (
                    gpu.driver_name.trim().is_empty(),
                    gpu.driver_info.trim().is_empty(),
                ) {
                    (false, false) => Some(format!("{} ({})", gpu.driver_name, gpu.driver_info)),
                    (false, true) => Some(gpu.driver_name),
                    (true, false) => Some(gpu.driver_info),
                    (true, true) => None,
                };
                (device, driver)
            }
            None => (None, None),
        }
    }
}

/// UI-thread descriptor for one user-started long job shown in Task Manager's "Your jobs" section.
#[derive(Clone, Debug, PartialEq)]
pub struct UserJobDescriptor {
    /// Stable row identifier across ticks.
    pub id: String,
    pub job_id: u64,
    pub target: StopTarget,
    pub owner: u64,
    pub kind: ProcessKind,
    /// Plain-word job title without the document name (the report prints this).
    pub label: String,
    /// Full document or file display name (wraps up to 2 lines in UI; omitted from reports).
    pub document_name: Option<String>,
    /// Whether an open tab owns this job and can be focused on click.
    pub has_tab: bool,
    /// Plain-word progress or queue state (e.g. "40 of 500 pages · about 12 min left", "Waiting").
    pub status: String,
    /// Progress fraction in `0.0..=1.0`, or `None` when indeterminate.
    pub fraction: Option<f32>,
    /// Root OS PID for this job's engine, or `None` while queued.
    pub root_pid: Option<u32>,
    pub can_stop: bool,
}

/// Sampled values for one user job (keeps process accounting honest and included in reports).
#[derive(Clone, Debug, PartialEq)]
pub struct UserJobSample {
    pub descriptor: UserJobDescriptor,
    pub memory_bytes: Option<u64>,
    pub cpu_percent: Option<f64>,
    pub process_count: usize,
}

/// Sampled values for one row.
#[derive(Clone, Debug, PartialEq)]
pub struct RowSample {
    pub descriptor: RowDescriptor,
    /// Private/proportional memory in bytes, or `None` for queued jobs and in-process servers.
    pub memory_bytes: Option<u64>,
    /// Processor usage in percent (100% = one logical core) between the previous and current sample.
    pub cpu_percent: Option<f64>,
}

/// Internal cache & graphics memory breakdown plus host RAM and chosen performance mode.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CacheSummary {
    pub page_tiles_cpu_bytes: u64,
    pub page_tiles_cpu_budget_bytes: u64,
    pub thumbnails_bytes: u64,
    pub thumbnails_budget_bytes: u64,
    pub previews_memory_bytes: u64,
    pub previews_memory_budget_bytes: u64,
    pub previews_disk_bytes: u64,
    pub gpu_bytes: u64,
    pub gpu_budget_bytes: u64,
    pub gpu_peak_bytes: u64,
    pub host_total_memory_bytes: Option<u64>,
    pub host_available_memory_bytes: Option<u64>,
    pub performance_mode: PerformanceMode,
    pub memory_tier: Option<Tier>,
    pub logical_cpus: usize,
}

/// One complete off-thread sample ready to display in the UI.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub rows: Vec<RowSample>,
    pub jobs: Vec<UserJobSample>,
    /// Honest sum of all numeric rows and user jobs (distinct process trees, no double-counting).
    pub total_memory_bytes: u64,
    /// Honest sum of CPU% across all sampled processes (`None` on the very first sample).
    pub total_cpu_percent: Option<f64>,
    pub total_process_count: usize,
    pub caches: CacheSummary,
    /// `None` while the engine has not told it.
    pub engine_version: Option<String>,
    /// Size on disk of the open documents.
    pub open_document_bytes: u64,
}

impl Snapshot {
    /// All rows for the "Memory and processor" table: internal rows plus live user jobs
    /// (reusing each job's already-sampled memory and CPU so Total matches the table exactly).
    pub fn process_rows(&self, job_subtitle: &str) -> Vec<RowSample> {
        let mut out = Vec::with_capacity(self.rows.len() + self.jobs.len());
        out.extend(self.rows.iter().cloned());
        for job in &self.jobs {
            out.push(RowSample {
                descriptor: RowDescriptor {
                    id: job.descriptor.id.clone(),
                    kind: job.descriptor.kind,
                    label: job.descriptor.label.clone(),
                    subtitle: job_subtitle.to_owned(),
                    document_name: job.descriptor.document_name.clone(),
                    root_pid: job.descriptor.root_pid,
                    in_process: false,
                    activity: job.descriptor.status.clone(),
                    can_end: false,
                    end_action: None,
                },
                memory_bytes: job.memory_bytes,
                cpu_percent: job.cpu_percent,
            });
        }
        out
    }
}

/// Keeps the last processor times, so the next sample can tell the use in between.
#[derive(Default)]
pub struct Sampler {
    previous_cpu_ns: HashMap<u32, u128>,
    previous_at: Option<Instant>,
    engine_version: EngineVersion,
}

impl Sampler {
    /// Reads every row's process tree and the size of the open `files`. Off the UI thread.
    pub fn sample(
        &mut self,
        descriptors: Vec<RowDescriptor>,
        caches: CacheSummary,
        files: &[PathBuf],
    ) -> Snapshot {
        self.sample_with_jobs(descriptors, Vec::new(), caches, files)
    }

    /// Reads internal rows and user jobs as distinct process trees (no double-counting under App).
    pub fn sample_with_jobs(
        &mut self,
        descriptors: Vec<RowDescriptor>,
        jobs: Vec<UserJobDescriptor>,
        caches: CacheSummary,
        files: &[PathBuf],
    ) -> Snapshot {
        let system = SystemSnapshot::capture(
            descriptors
                .iter()
                .filter_map(|row| row.root_pid)
                .chain(jobs.iter().filter_map(|job| job.root_pid)),
        );
        let now = Instant::now();
        let elapsed = self.previous_at.replace(now).map(|at| now - at);

        // Every other row's or job's process belongs to it. The app's row takes what is left.
        let row_roots: HashSet<u32> = descriptors
            .iter()
            .filter(|row| row.kind != ProcessKind::App)
            .filter_map(|row| row.root_pid)
            .chain(jobs.iter().filter_map(|job| job.root_pid))
            .collect();
        let mut cpu_ns = HashMap::new();
        let mut snapshot = Snapshot {
            rows: Vec::with_capacity(descriptors.len()),
            jobs: Vec::with_capacity(jobs.len()),
            total_memory_bytes: 0,
            total_cpu_percent: None,
            total_process_count: 0,
            caches,
            engine_version: self
                .engine_version
                .known(|| crate::engine::engine_path().ok()),
            open_document_bytes: files
                .iter()
                .filter_map(|path| std::fs::metadata(path).ok())
                .map(|file| file.len())
                .sum(),
        };
        let mut measure = |root_pid: Option<u32>| -> (Option<u64>, Option<f64>, usize) {
            let mut memory_bytes = None;
            let mut used_ns = None;
            let mut count = 0usize;
            let pids = root_pid
                .map(|root| system.collect_subtree(root, &row_roots))
                .unwrap_or_default();
            for pid in pids {
                let Some(reading) = system.reading(pid) else {
                    continue;
                };
                *memory_bytes.get_or_insert(0) += reading.memory_bytes;
                count += 1;
                snapshot.total_process_count += 1;
                cpu_ns.insert(pid, reading.cpu_time_ns);
                if let Some(before) = self.previous_cpu_ns.get(&pid) {
                    *used_ns.get_or_insert(0) += reading.cpu_time_ns.saturating_sub(*before);
                }
            }
            let cpu_percent = used_ns
                .zip(elapsed)
                .map(|(used, elapsed)| used as f64 / elapsed.as_nanos().max(1) as f64 * 100.0);
            snapshot.total_memory_bytes += memory_bytes.unwrap_or(0);
            if let Some(cpu) = cpu_percent {
                *snapshot.total_cpu_percent.get_or_insert(0.0) += cpu;
            }
            (memory_bytes, cpu_percent, count)
        };
        for descriptor in descriptors {
            let (memory_bytes, cpu_percent, _) = measure(descriptor.root_pid);
            snapshot.rows.push(RowSample {
                descriptor,
                memory_bytes,
                cpu_percent,
            });
        }
        for descriptor in jobs {
            let (memory_bytes, cpu_percent, process_count) = measure(descriptor.root_pid);
            snapshot.jobs.push(UserJobSample {
                descriptor,
                memory_bytes,
                cpu_percent,
                process_count,
            });
        }
        self.previous_cpu_ns = cpu_ns;
        snapshot
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortColumn {
    #[default]
    Name,
    Memory,
    Cpu,
    Activity,
}

/// Manages table row ordering so:
/// - Name/Activity sorts keep rows strictly in place across live metric ticks.
/// - Memory/CPU sorts reorder at most once every `REORDER_COOLDOWN` (3 s) and never while
///   the pointer hovers over the table.
#[derive(Clone, Debug, Default)]
pub struct SortState {
    pub column: SortColumn,
    pub descending: bool,
    pinned_order: Vec<String>,
    last_reorder: Option<Instant>,
}

impl SortState {
    /// Toggles sort direction on the active column, or selects a new column (numeric columns
    /// default to descending; text columns default to ascending) and forces an immediate reorder.
    pub fn toggle_column(&mut self, column: SortColumn, now: Instant, rows: &[RowSample]) {
        if self.column == column {
            self.descending = !self.descending;
        } else {
            self.column = column;
            self.descending = matches!(column, SortColumn::Memory | SortColumn::Cpu);
        }
        self.recompute_order(rows, now);
    }

    /// Returns indices into `rows` in display order, respecting hover freeze and cooldown.
    pub fn ordered_indices(
        &mut self,
        rows: &[RowSample],
        now: Instant,
        pointer_over_table: bool,
    ) -> Vec<usize> {
        let live_numeric = matches!(self.column, SortColumn::Memory | SortColumn::Cpu);
        let should_reorder = if !live_numeric || self.pinned_order.is_empty() {
            true
        } else if pointer_over_table {
            false
        } else {
            self.last_reorder
                .is_none_or(|prev| now.saturating_duration_since(prev) >= REORDER_COOLDOWN)
        };

        if should_reorder {
            self.recompute_order(rows, now);
        }

        let by_id: HashMap<&str, usize> = rows
            .iter()
            .enumerate()
            .map(|(idx, row)| (row.descriptor.id.as_str(), idx))
            .collect();
        let mut seen = vec![false; rows.len()];
        let mut ordered = Vec::with_capacity(rows.len());

        for id in &self.pinned_order {
            if let Some(&idx) = by_id.get(id.as_str()) {
                ordered.push(idx);
                seen[idx] = true;
            }
        }
        // Append any brand-new rows deterministically at the bottom until the next reorder.
        let mut newcomers: Vec<usize> = (0..rows.len()).filter(|&i| !seen[i]).collect();
        newcomers.sort_by(|&a, &b| compare_rows(&rows[a], &rows[b], self.column, self.descending));
        ordered.extend(newcomers);
        ordered
    }

    fn recompute_order(&mut self, rows: &[RowSample], now: Instant) {
        let mut indices: Vec<usize> = (0..rows.len()).collect();
        indices.sort_by(|&a, &b| compare_rows(&rows[a], &rows[b], self.column, self.descending));
        self.pinned_order = indices
            .into_iter()
            .map(|idx| rows[idx].descriptor.id.clone())
            .collect();
        self.last_reorder = Some(now);
    }
}

fn compare_rows(a: &RowSample, b: &RowSample, column: SortColumn, descending: bool) -> Ordering {
    let primary = match column {
        SortColumn::Name => a.descriptor.kind.cmp(&b.descriptor.kind).then_with(|| {
            let title = |row: &RowSample| row.descriptor.title().to_lowercase();
            title(a).cmp(&title(b))
        }),
        SortColumn::Memory => a.memory_bytes.cmp(&b.memory_bytes),
        SortColumn::Cpu => match (a.cpu_percent, b.cpu_percent) {
            (Some(x), Some(y)) => x.total_cmp(&y),
            (Some(_), None) => Ordering::Greater,
            (None, Some(_)) => Ordering::Less,
            (None, None) => Ordering::Equal,
        },
        SortColumn::Activity => a
            .descriptor
            .activity
            .to_lowercase()
            .cmp(&b.descriptor.activity.to_lowercase()),
    };
    let directed = if descending {
        primary.reverse()
    } else {
        primary
    };
    directed.then_with(|| a.descriptor.id.cmp(&b.descriptor.id))
}

/// Builds a local plain-text report for the clipboard. Document names are always omitted
/// for privacy and replaced with consistent placeholders (`Document 1`, `Document 2`, ...).
pub fn format_report(
    snapshot: &Snapshot,
    ctx: &ReportContext,
    format_bytes: impl Fn(u64) -> String,
) -> String {
    let mut out = String::with_capacity(1536);
    let _ = writeln!(
        out,
        "{} {} (commit {}) - Task Manager Report",
        ctx.app_name, ctx.app_version, ctx.app_commit
    );
    let _ = writeln!(out, "Document names omitted for privacy.");
    let engine = snapshot.engine_version.as_deref().unwrap_or("unknown");
    let _ = writeln!(out, "Engine: {engine}");
    let _ = writeln!(
        out,
        "System: {} ({})",
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    let _ = writeln!(
        out,
        "Display scale: {:.2}x (UI scale: {:.2}x)",
        ctx.screen_scale, ctx.ui_scale
    );
    if ctx.gpu_device.is_some() || ctx.gpu_driver.is_some() {
        let device = ctx.gpu_device.as_deref().unwrap_or("unknown");
        let driver = ctx.gpu_driver.as_deref().unwrap_or("unknown");
        let _ = writeln!(out, "Graphics: {device} | Driver: {driver}");
    }
    let _ = writeln!(
        out,
        "Open documents: {} ({} pages, {} total)",
        ctx.open_document_count,
        ctx.open_document_pages,
        format_bytes(snapshot.open_document_bytes)
    );
    let _ = writeln!(out, "Memory metric: {}", sys::MEMORY_METRIC);
    let host_total = snapshot
        .caches
        .host_total_memory_bytes
        .map(&format_bytes)
        .unwrap_or_else(|| "unknown".into());
    let host_avail = snapshot
        .caches
        .host_available_memory_bytes
        .map(&format_bytes)
        .unwrap_or_else(|| "unknown".into());
    let tier = snapshot
        .caches
        .memory_tier
        .map(Tier::name)
        .unwrap_or("unknown");
    let _ = writeln!(
        out,
        "System memory: {host_avail} free / {host_total} total ({} logical CPUs)",
        snapshot.caches.logical_cpus
    );
    let _ = writeln!(
        out,
        "Performance mode: {} (tier: {tier})",
        snapshot.caches.performance_mode.as_str()
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "Processes ({} OS processes):",
        snapshot.total_process_count
    );

    fn anonymize<'a>(
        documents: &mut Vec<&'a str>,
        label: &str,
        document_name: Option<&'a str>,
    ) -> String {
        match document_name {
            Some(document) => {
                let known = documents.iter().position(|name| *name == document);
                let index = known.unwrap_or_else(|| {
                    documents.push(document);
                    documents.len() - 1
                });
                format!("{label} (Document {})", index + 1)
            }
            None => label.to_owned(),
        }
    }

    let mut documents: Vec<&str> = Vec::new();

    for row in &snapshot.rows {
        let name = anonymize(
            &mut documents,
            &row.descriptor.label,
            row.descriptor.document_name.as_deref(),
        );
        let mem = if row.descriptor.in_process {
            "in the app".into()
        } else {
            row.memory_bytes
                .map(&format_bytes)
                .unwrap_or_else(|| "-".into())
        };
        let cpu = if row.descriptor.in_process {
            "in the app".into()
        } else {
            row.cpu_percent
                .map(|v| format!("{v:.1}%"))
                .unwrap_or_else(|| "-".into())
        };
        let activity = &row.descriptor.activity;
        let _ = writeln!(out, "  {name} | Memory: {mem} | CPU: {cpu} | {activity}");
    }
    for job in &snapshot.jobs {
        let name = anonymize(
            &mut documents,
            &job.descriptor.label,
            job.descriptor.document_name.as_deref(),
        );
        let mem = job
            .memory_bytes
            .map(&format_bytes)
            .unwrap_or_else(|| "-".into());
        let cpu = job
            .cpu_percent
            .map(|v| format!("{v:.1}%"))
            .unwrap_or_else(|| "-".into());
        let status = &job.descriptor.status;
        let _ = writeln!(out, "  {name} | Memory: {mem} | CPU: {cpu} | {status}");
    }
    let total_cpu = snapshot
        .total_cpu_percent
        .map(|v| format!("{v:.1}%"))
        .unwrap_or_else(|| "-".into());
    let _ = writeln!(
        out,
        "  Total | Memory: {} | CPU: {total_cpu}",
        format_bytes(snapshot.total_memory_bytes)
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "Caches & Graphics Memory:");
    let _ = writeln!(
        out,
        "  Page pictures (CPU): {} / {}",
        format_bytes(snapshot.caches.page_tiles_cpu_bytes),
        format_bytes(snapshot.caches.page_tiles_cpu_budget_bytes)
    );
    let _ = writeln!(
        out,
        "  Thumbnails: {} / {}",
        format_bytes(snapshot.caches.thumbnails_bytes),
        format_bytes(snapshot.caches.thumbnails_budget_bytes)
    );
    let _ = writeln!(
        out,
        "  Previews (RAM): {} / {} (on disk: {})",
        format_bytes(snapshot.caches.previews_memory_bytes),
        format_bytes(snapshot.caches.previews_memory_budget_bytes),
        format_bytes(snapshot.caches.previews_disk_bytes)
    );
    let _ = writeln!(
        out,
        "  Graphics memory (GPU): {} / {} (peak: {})",
        format_bytes(snapshot.caches.gpu_bytes),
        format_bytes(snapshot.caches.gpu_budget_bytes),
        format_bytes(snapshot.caches.gpu_peak_bytes)
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(
        id: &str,
        kind: ProcessKind,
        label: &str,
        doc: Option<&str>,
        mem: Option<u64>,
        cpu: Option<f64>,
    ) -> RowSample {
        RowSample {
            descriptor: RowDescriptor {
                id: id.into(),
                kind,
                label: label.into(),
                subtitle: String::new(),
                document_name: doc.map(str::to_owned),
                root_pid: None,
                in_process: mem.is_none(),
                activity: "Idle".into(),
                can_end: kind != ProcessKind::App
                    && kind != ProcessKind::DocumentReadJob
                    && kind != ProcessKind::AssistantServer,
                end_action: None,
            },
            memory_bytes: mem,
            cpu_percent: cpu,
        }
    }

    #[test]
    fn a_row_owns_its_processes_and_the_second_sample_tells_their_use() {
        let app = RowDescriptor {
            root_pid: Some(std::process::id()),
            in_process: false,
            ..row("app", ProcessKind::App, "App", None, None, None).descriptor
        };
        let server = row(
            "server",
            ProcessKind::AssistantServer,
            "Server",
            None,
            None,
            None,
        );
        let rows = vec![app, server.descriptor];
        let mut sampler = Sampler::default();
        let first = sampler.sample(rows.clone(), CacheSummary::default(), &[]);
        assert!(first.rows[0].memory_bytes.unwrap() > 0);
        assert_eq!(first.rows[0].cpu_percent, None);
        assert_eq!(first.rows[1].memory_bytes, None);
        assert_eq!(
            first.total_memory_bytes,
            first.rows[0].memory_bytes.unwrap()
        );
        let second = sampler.sample(rows, CacheSummary::default(), &[]);
        assert!(second.rows[0].cpu_percent.is_some());
        assert_eq!(second.total_cpu_percent, second.rows[0].cpu_percent);
    }

    #[cfg(unix)]
    #[test]
    fn a_stuck_engine_leaves_the_version_unknown_and_the_numbers_alone() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt as _;
        use std::os::unix::fs::OpenOptionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let entered = dir.path().join("entered");
        let gate = dir.path().join("gate");
        let gate_c = CString::new(gate.as_os_str().as_bytes()).unwrap();
        // SAFETY: valid NUL-terminated path and mode for a fresh FIFO inside tempdir.
        assert_eq!(unsafe { libc::mkfifo(gate_c.as_ptr(), 0o600) }, 0);

        let gated_engine = dir.path().join("gated-engine");
        crate::test_exec::write_script(
            &gated_engine,
            &format!(
                "#!/bin/sh\n: > '{}'\nIFS= read -r _ < '{}'\necho 'evb-engine 9.9.9'\n",
                entered.display(),
                gate.display()
            ),
        );

        let started = Instant::now();
        let mut sampler = Sampler::default();
        sampler.engine_version.limit = Some(Duration::from_secs(60));
        // Exercise the production first-call entry on a fresh EngineVersion.
        assert_eq!(
            sampler.engine_version.known(|| Some(gated_engine.clone())),
            None
        );
        let app = RowDescriptor {
            root_pid: Some(std::process::id()),
            ..row("app", ProcessKind::App, "App", None, None, None).descriptor
        };
        let snapshot = sampler.sample(vec![app], CacheSummary::default(), &[]);
        // chance-ok: gated engine probe is held at FIFO up to 60 s so returning under 30 s proves sample does not wait
        assert!(started.elapsed() < Duration::from_secs(30));
        assert!(snapshot.total_memory_bytes > 0);
        assert_eq!(snapshot.engine_version, None);
        let report = format_report(&snapshot, &ReportContext::default(), |bytes| {
            bytes.to_string()
        });
        assert!(report.contains("Engine: unknown"));

        // Require the child to have actually started and reached the held gate.
        let entered_deadline = Instant::now() + Duration::from_secs(30);
        while !entered.exists() {
            assert!(
                sampler
                    .engine_version
                    .answer
                    .as_ref()
                    .is_none_or(|a| a.get().is_none()),
                "gated engine fixture exited before reaching the gate"
            );
            assert!(
                Instant::now() < entered_deadline,
                "gated engine fixture never started"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            sampler
                .engine_version
                .known(|| unreachable!("probe must already be started")),
            None,
            "held probe must remain unknown before release"
        );
        // Release the FIFO gate without blocking forever if the child exited after `entered`:
        // open nonblocking, retry ENXIO ("no reader yet") under the deadline, and fail at once
        // if the probe has already ended.
        let finish_deadline = Instant::now() + Duration::from_secs(30);
        let unblock = loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&gate)
            {
                Ok(file) => break file,
                Err(error) if error.raw_os_error() == Some(libc::ENXIO) => {
                    assert!(
                        sampler
                            .engine_version
                            .answer
                            .as_ref()
                            .is_none_or(|a| a.get().is_none()),
                        "gated engine fixture exited before opening the FIFO gate"
                    );
                    assert!(
                        Instant::now() < finish_deadline,
                        "gated engine fixture never opened the FIFO gate for reading"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("failed to open FIFO gate nonblocking: {error}"),
            }
        };
        drop(unblock);
        loop {
            if let Some(version) = sampler
                .engine_version
                .known(|| unreachable!("probe must already be started"))
            {
                assert_eq!(version, "evb-engine 9.9.9");
                break;
            }
            assert!(
                sampler
                    .engine_version
                    .answer
                    .as_ref()
                    .is_none_or(|a| !matches!(a.get(), Some(None))),
                "released engine fixture exited without reporting its version"
            );
            assert!(
                Instant::now() < finish_deadline,
                "released engine fixture never reported its version"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        let engine = dir.path().join("engine");
        // Its child keeps the output open after the engine itself is stopped.
        let receipt = engine.with_extension("started");
        crate::test_exec::write_script(
            &engine,
            "#!/bin/sh\nsleep 60 &\n: > \"$0.started\"\nexec sleep 61\n",
        );

        let started = Instant::now();
        let error = probe_engine_version_within(&engine, VERSION_LIMIT).unwrap_err();
        assert!(receipt.exists(), "timeout fixture never started: {error}");
        assert_eq!(
            error,
            format!("{engine:?} timed out after {} s", VERSION_LIMIT.as_secs())
        );
        // chance-ok: stuck engine and its pipe-holding child sleep 60 s so returning under VERSION_LIMIT + 30 s proves bounded_command stops the engine and returns without waiting on orphaned pipe readers
        assert!(started.elapsed() < VERSION_LIMIT + Duration::from_secs(30));
    }

    #[test]
    fn memory_sort_respects_cooldown_and_never_reorders_under_pointer() {
        let t0 = Instant::now();
        let mut sort = SortState::default();
        let initial = vec![
            row(
                "a",
                ProcessKind::PageReader,
                "Page reader",
                Some("alpha.pdf"),
                Some(100),
                Some(1.0),
            ),
            row(
                "b",
                ProcessKind::PageReader,
                "Page reader",
                Some("beta.pdf"),
                Some(500),
                Some(2.0),
            ),
        ];
        sort.toggle_column(SortColumn::Memory, t0, &initial);
        assert_eq!(sort.ordered_indices(&initial, t0, false), vec![1, 0]);

        // Memory flips so row `a` is now larger than row `b`.
        let flipped = vec![
            row(
                "a",
                ProcessKind::PageReader,
                "Page reader",
                Some("alpha.pdf"),
                Some(900),
                Some(1.0),
            ),
            row(
                "b",
                ProcessKind::PageReader,
                "Page reader",
                Some("beta.pdf"),
                Some(500),
                Some(2.0),
            ),
        ];
        // Within cooldown (1s < 3s): order stays pinned.
        assert_eq!(
            sort.ordered_indices(&flipped, t0 + Duration::from_secs(1), false),
            vec![1, 0]
        );
        // Past cooldown (4s >= 3s) but pointer hovers over table: still pinned!
        assert_eq!(
            sort.ordered_indices(&flipped, t0 + Duration::from_secs(4), true),
            vec![1, 0]
        );
        // Pointer leaves after cooldown: now reorders cleanly.
        assert_eq!(
            sort.ordered_indices(&flipped, t0 + Duration::from_secs(4), false),
            vec![0, 1]
        );
    }

    #[test]
    fn report_always_omits_document_names_and_includes_environment_metadata() {
        let snap = Snapshot {
            rows: vec![
                row(
                    "app",
                    ProcessKind::App,
                    "EVB Viewer Next",
                    None,
                    Some(1024 * 1024),
                    Some(2.5),
                ),
                row(
                    "doc1",
                    ProcessKind::PageReader,
                    "Page reader",
                    Some("SecretTaxReturn.pdf"),
                    Some(2 * 1024 * 1024),
                    Some(0.4),
                ),
                row(
                    "ocr1",
                    ProcessKind::OcrJob,
                    "OCR",
                    Some("SecretTaxReturn.pdf"),
                    Some(3 * 1024 * 1024),
                    Some(140.0),
                ),
                row(
                    "image-export",
                    ProcessKind::ExportJob,
                    "Export",
                    Some("PrivateExport.pdf"),
                    None,
                    None,
                ),
                row(
                    "mcp:ext",
                    ProcessKind::AssistantServer,
                    "Assistant server",
                    None,
                    None,
                    None,
                ),
            ],
            jobs: vec![UserJobSample {
                descriptor: UserJobDescriptor {
                    id: "job:7".into(),
                    job_id: 7,
                    target: StopTarget::Engine,
                    owner: 1,
                    kind: ProcessKind::OcrJob,
                    label: "Text recognition".into(),
                    document_name: Some("SecretTaxReturn.pdf".into()),
                    has_tab: true,
                    status: "40 of 500 pages · about 12 min left".into(),
                    fraction: Some(0.08),
                    root_pid: None,
                    can_stop: true,
                },
                memory_bytes: Some(4 * 1024 * 1024),
                cpu_percent: Some(88.5),
                process_count: 1,
            }],
            total_memory_bytes: 10 * 1024 * 1024,
            total_cpu_percent: Some(231.4),
            total_process_count: 4,
            caches: CacheSummary {
                host_total_memory_bytes: Some(16 << 30),
                host_available_memory_bytes: Some(8 << 30),
                logical_cpus: 8,
                ..CacheSummary::default()
            },
            engine_version: Some("evb-engine 0.1.0".into()),
            open_document_bytes: 987_654,
        };
        assert_eq!(snap.rows[2].descriptor.title(), "OCR: SecretTaxReturn.pdf");
        let ctx = ReportContext {
            app_name: "EVB Viewer Next".into(),
            app_version: "0.1.0".into(),
            app_commit: "abc123def456".into(),
            screen_scale: 2.0,
            ui_scale: 1.0,
            gpu_device: Some("Test GPU".into()),
            gpu_driver: Some("Vulkan 1.3".into()),
            open_document_count: 1,
            open_document_pages: 42,
        };
        let fmt = |b: u64| format!("{b} B");
        let report = format_report(&snap, &ctx, fmt);
        assert!(!report.contains("SecretTaxReturn.pdf"));
        assert!(!report.contains("PrivateExport.pdf"));
        assert!(report.contains("Export (Document 2)"));
        assert!(report.contains("Document names omitted for privacy."));
        assert!(report.contains("commit abc123def456"));
        assert!(report.contains("Engine: evb-engine 0.1.0"));
        assert!(report.contains("Display scale: 2.00x"));
        assert!(report.contains("Graphics: Test GPU | Driver: Vulkan 1.3"));
        assert!(report.contains("Open documents: 1 (42 pages, 987654 B total)"));
        assert!(report.contains("Page reader (Document 1)"));
        assert!(report.contains("OCR (Document 1)"));
        assert!(report.contains("Text recognition (Document 1)"));
        assert!(report.contains("40 of 500 pages · about 12 min left"));
        assert!(report.contains("Memory: in the app | CPU: in the app"));

        // `process_rows` includes running user jobs alongside internal rows so the table's
        // Memory and Processor columns sum directly to the grand totals without double-counting.
        let table_rows = snap.process_rows("Background job");
        assert_eq!(table_rows.len(), snap.rows.len() + snap.jobs.len());
        let sum_mem: u64 = table_rows.iter().filter_map(|r| r.memory_bytes).sum();
        let sum_cpu: f64 = table_rows.iter().filter_map(|r| r.cpu_percent).sum();
        assert_eq!(sum_mem, snap.total_memory_bytes);
        assert!((sum_cpu - snap.total_cpu_percent.unwrap()).abs() < 0.001);
    }
}
