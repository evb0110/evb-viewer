//! Task Manager sampling engine, stable sorting state, and local plain-text report builder.
//!
//! Sampling runs exclusively off the UI thread while the Task Manager page is open and visible.
//! When closed, no `Sampler`, timer, or background thread exists.

pub mod sys;

use crate::{ledger::Tier, shell::settings::PerformanceMode};
use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
    fmt::Write as _,
    sync::atomic::{AtomicUsize, Ordering as AtomicOrdering},
    time::{Duration, Instant},
};
use sys::{MemoryMetric, SystemSnapshot};

/// Minimum interval between automatic reorders while sorting by live numeric columns.
pub const REORDER_COOLDOWN: Duration = Duration::from_secs(3);

/// Live count of instantiated `Sampler` instances; must be zero whenever Task Manager is closed.
static ACTIVE_SAMPLERS: AtomicUsize = AtomicUsize::new(0);

/// Returns how many `Sampler` instances currently exist in the process.
pub fn active_sampler_count() -> usize {
    ACTIVE_SAMPLERS.load(AtomicOrdering::Relaxed)
}

#[cfg(test)]
pub(crate) fn sampler_test_guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// High-level category for a Task Manager table row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProcessKind {
    App,
    PageReader,
    OcrJob,
    ScanCleanupJob,
    OptimizeJob,
    ExportJob,
    PrintJob,
    CombineJob,
    SearchJob,
    DocumentMutationJob,
    AssistantProgram,
    AssistantServer,
}

/// Safe action associated with the row's End/Restart button.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EndAction {
    /// Restarts the document's `evb-engine view` process at the same page and zoom.
    RestartReader { document_key: u64 },
    /// Cancels a durable background job via `jobs::Supervisor::cancel`.
    CancelJob { job_id: u64 },
    /// Stops an active document text-search worker.
    CancelSearch { document_key: u64 },
    /// Stops an assistant provider CLI process tree while keeping chat history.
    StopAssistantProgram {
        instance: String,
        tab: String,
        document: Option<u64>,
    },
}

/// UI-thread descriptor handed to the off-thread sampler on each tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowDescriptor {
    /// Stable row identifier used to preserve row placement across ticks.
    pub id: String,
    pub kind: ProcessKind,
    /// Localized plain-word primary title.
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
    /// Technical activity detail used in the plain-text diagnostic report (falls back to `activity`).
    pub report_activity: Option<String>,
    /// Strictly `false` for the main app, assistant servers, and anything that could lose edits.
    pub can_end: bool,
    pub end_action: Option<EndAction>,
}

/// Environment and document-aggregate metadata included in the plain-text diagnostic report.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReportContext {
    pub app_name: String,
    pub app_version: String,
    pub app_commit: String,
    pub engine_version: Option<String>,
    pub screen_scale: f32,
    pub ui_scale: f32,
    pub gpu_device: Option<String>,
    pub gpu_driver: Option<String>,
    pub open_document_count: usize,
    pub open_document_pages: usize,
    pub open_document_bytes: u64,
}

/// Probes `evb-engine --version` once off the UI thread. Never called while Task Manager is closed.
pub fn probe_engine_version() -> Option<String> {
    let engine = crate::engine::engine_path().ok()?;
    let output = std::process::Command::new(engine)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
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

/// Sampled values for one row.
#[derive(Clone, Debug, PartialEq)]
pub struct RowSample {
    pub descriptor: RowDescriptor,
    /// Exact OS PIDs attributed to this row (root + descendants, pairwise disjoint across rows).
    pub pids: Vec<u32>,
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
    pub sampled_at: Instant,
    pub metric: MemoryMetric,
    pub rows: Vec<RowSample>,
    /// Honest sum of all numeric rows (distinct process trees, no double-counting).
    pub total_memory_bytes: u64,
    /// Honest sum of CPU% across all sampled processes (`None` on the very first sample).
    pub total_cpu_percent: Option<f64>,
    pub total_process_count: usize,
    pub caches: CacheSummary,
}

/// Stateful per-open-view sampler that tracks prior CPU times to compute deltas between ticks.
/// Dropping it frees all state and decrements `ACTIVE_SAMPLERS` to zero.
pub struct Sampler {
    previous_cpu_ns: HashMap<u32, u128>,
    previous_at: Option<Instant>,
}

impl Default for Sampler {
    fn default() -> Self {
        Self::new()
    }
}

impl Sampler {
    pub fn new() -> Self {
        ACTIVE_SAMPLERS.fetch_add(1, AtomicOrdering::Relaxed);
        Self {
            previous_cpu_ns: HashMap::new(),
            previous_at: None,
        }
    }

    /// Samples all descriptors using live OS metrics. Intended to run on a background thread.
    pub fn sample(
        &mut self,
        self_pid: u32,
        descriptors: Vec<RowDescriptor>,
        caches: CacheSummary,
    ) -> Snapshot {
        let mut roots = Vec::with_capacity(descriptors.len() + 1);
        if self_pid != 0 {
            roots.push(self_pid);
        }
        for desc in &descriptors {
            if let Some(pid) = desc.root_pid
                && pid != 0
            {
                roots.push(pid);
            }
        }
        let sys_snap = SystemSnapshot::capture(&roots);
        self.compute_snapshot(self_pid, descriptors, caches, &sys_snap, Instant::now())
    }

    fn compute_snapshot(
        &mut self,
        self_pid: u32,
        descriptors: Vec<RowDescriptor>,
        caches: CacheSummary,
        sys_snap: &SystemSnapshot,
        now: Instant,
    ) -> Snapshot {
        let elapsed_ns = self
            .previous_at
            .and_then(|prev| now.checked_duration_since(prev))
            .map(|d| d.as_nanos())
            .filter(|&ns| ns > 0);

        // All non-App tracked root PIDs so every tracked child owns its own subtree cleanly
        // and the App row claims only itself plus untracked descendants.
        let mut child_roots: HashSet<u32> = HashSet::new();
        for desc in &descriptors {
            if desc.kind != ProcessKind::App
                && let Some(pid) = desc.root_pid
                && pid != 0
            {
                child_roots.insert(pid);
            }
        }

        // First collect subtrees for tracked non-App rows, keeping PIDs strictly disjoint.
        let mut claimed_by_children: HashSet<u32> = HashSet::new();
        let mut row_pids: Vec<Vec<u32>> = vec![Vec::new(); descriptors.len()];
        for (idx, desc) in descriptors.iter().enumerate() {
            if desc.kind == ProcessKind::App || desc.in_process {
                continue;
            }
            let Some(root) = desc.root_pid.filter(|&p| p != 0) else {
                continue;
            };
            let mut stop_at = child_roots.clone();
            stop_at.remove(&root);
            stop_at.extend(&claimed_by_children);
            let pids = sys_snap.collect_subtree(root, &stop_at);
            claimed_by_children.extend(&pids);
            row_pids[idx] = pids;
        }

        // Next collect the App row's subtree: self + any unclaimed descendants.
        for (idx, desc) in descriptors.iter().enumerate() {
            if desc.kind == ProcessKind::App {
                let root = desc.root_pid.unwrap_or(self_pid);
                row_pids[idx] = sys_snap.collect_subtree(root, &claimed_by_children);
            }
        }

        let mut next_cpu_ns: HashMap<u32, u128> = HashMap::new();
        let mut metric = MemoryMetric::platform_default();
        let mut saw_metric = false;
        let mut rows = Vec::with_capacity(descriptors.len());
        let mut total_memory_bytes = 0u64;
        let mut total_cpu_sum = 0.0f64;
        let mut any_cpu = false;
        let mut total_process_count = 0usize;

        for (desc, pids) in descriptors.into_iter().zip(row_pids) {
            if desc.in_process || pids.is_empty() {
                rows.push(RowSample {
                    descriptor: desc,
                    pids: Vec::new(),
                    memory_bytes: None,
                    cpu_percent: None,
                });
                continue;
            }
            let mut mem_sum = 0u64;
            let mut any_mem = false;
            let mut delta_cpu_ns = 0u128;
            let mut any_delta = false;
            let mut alive_count = 0usize;

            for &pid in &pids {
                let Some(reading) = sys_snap.reading(pid) else {
                    continue;
                };
                alive_count += 1;
                if !saw_metric {
                    metric = reading.metric;
                    saw_metric = true;
                }
                mem_sum = mem_sum.saturating_add(reading.memory_bytes);
                any_mem = true;
                next_cpu_ns.insert(pid, reading.cpu_time_ns);
                if let Some(&prev_ns) = self.previous_cpu_ns.get(&pid) {
                    delta_cpu_ns =
                        delta_cpu_ns.saturating_add(reading.cpu_time_ns.saturating_sub(prev_ns));
                    any_delta = true;
                }
            }

            let memory_bytes = any_mem.then_some(mem_sum);
            let cpu_percent = match (elapsed_ns, any_delta) {
                (Some(wall_ns), true) => Some((delta_cpu_ns as f64 / wall_ns as f64) * 100.0),
                _ => None,
            };
            if let Some(mem) = memory_bytes {
                total_memory_bytes = total_memory_bytes.saturating_add(mem);
            }
            if let Some(cpu) = cpu_percent {
                total_cpu_sum += cpu;
                any_cpu = true;
            }
            total_process_count += alive_count;

            rows.push(RowSample {
                descriptor: desc,
                pids,
                memory_bytes,
                cpu_percent,
            });
        }

        self.previous_cpu_ns = next_cpu_ns;
        self.previous_at = Some(now);

        Snapshot {
            sampled_at: now,
            metric,
            rows,
            total_memory_bytes,
            total_cpu_percent: any_cpu.then_some(total_cpu_sum),
            total_process_count,
            caches,
        }
    }
}

impl Drop for Sampler {
    fn drop(&mut self) {
        ACTIVE_SAMPLERS.fetch_sub(1, AtomicOrdering::Relaxed);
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
        let should_reorder = if !live_numeric {
            true
        } else if self.pinned_order.is_empty() {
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
        SortColumn::Name => a
            .descriptor
            .kind
            .cmp(&b.descriptor.kind)
            .then_with(|| {
                a.descriptor
                    .label
                    .to_lowercase()
                    .cmp(&b.descriptor.label.to_lowercase())
            })
            .then_with(|| {
                a.descriptor
                    .document_name
                    .as_deref()
                    .unwrap_or("")
                    .to_lowercase()
                    .cmp(
                        &b.descriptor
                            .document_name
                            .as_deref()
                            .unwrap_or("")
                            .to_lowercase(),
                    )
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
    let engine = ctx.engine_version.as_deref().unwrap_or("unknown");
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
        format_bytes(ctx.open_document_bytes)
    );
    let _ = writeln!(out, "Memory metric: {}", snapshot.metric.as_str());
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

    let mut anonymized: HashMap<String, usize> = HashMap::new();
    let mut next_doc = 1usize;

    for row in &snapshot.rows {
        let name = match &row.descriptor.document_name {
            Some(doc) => {
                let n = *anonymized.entry(doc.clone()).or_insert_with(|| {
                    let current = next_doc;
                    next_doc += 1;
                    current
                });
                let base = if row.descriptor.label == *doc {
                    match row.descriptor.kind {
                        ProcessKind::PageReader => "Page reader",
                        _ => "Document",
                    }
                } else {
                    row.descriptor.label.as_str()
                };
                format!("{base} (Document {n})")
            }
            None => row.descriptor.label.clone(),
        };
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
        let activity = row
            .descriptor
            .report_activity
            .as_deref()
            .unwrap_or(&row.descriptor.activity);
        let _ = writeln!(out, "  {name} | Memory: {mem} | CPU: {cpu} | {activity}");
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
                report_activity: None,
                can_end: kind != ProcessKind::App
                    && kind != ProcessKind::DocumentMutationJob
                    && kind != ProcessKind::AssistantServer,
                end_action: None,
            },
            pids: Vec::new(),
            memory_bytes: mem,
            cpu_percent: cpu,
        }
    }

    #[test]
    fn sampler_lifecycle_has_zero_active_samplers_when_dropped() {
        let _guard = sampler_test_guard();
        let before = active_sampler_count();
        {
            let mut sampler = Sampler::new();
            assert_eq!(active_sampler_count(), before + 1);
            let self_pid = std::process::id();
            let first = sampler.sample(
                self_pid,
                vec![
                    RowDescriptor {
                        id: "app".into(),
                        kind: ProcessKind::App,
                        label: "EVB Viewer Next".into(),
                        subtitle: String::new(),
                        document_name: None,
                        root_pid: Some(self_pid),
                        in_process: false,
                        activity: "Idle".into(),
                        report_activity: None,
                        can_end: false,
                        end_action: None,
                    },
                    RowDescriptor {
                        id: "mcp:embedded".into(),
                        kind: ProcessKind::AssistantServer,
                        label: "Assistant server".into(),
                        subtitle: String::new(),
                        document_name: None,
                        root_pid: None,
                        in_process: true,
                        activity: "Active".into(),
                        report_activity: Some("MCP 127.0.0.1:54321".into()),
                        can_end: false,
                        end_action: None,
                    },
                ],
                CacheSummary::default(),
            );
            assert_eq!(first.rows.len(), 2);
            assert!(first.rows[0].memory_bytes.unwrap_or(0) > 0);
            assert_eq!(
                first.rows[0].cpu_percent, None,
                "first sample has no CPU delta yet"
            );
            assert_eq!(
                first.rows[1].memory_bytes, None,
                "in-process server is not double-counted"
            );
            assert_eq!(
                first.total_memory_bytes,
                first.rows[0].memory_bytes.unwrap()
            );

            std::thread::sleep(Duration::from_millis(20));
            let second = sampler.sample(
                self_pid,
                vec![RowDescriptor {
                    id: "app".into(),
                    kind: ProcessKind::App,
                    label: "EVB Viewer Next".into(),
                    subtitle: String::new(),
                    document_name: None,
                    root_pid: Some(self_pid),
                    in_process: false,
                    activity: "Idle".into(),
                    report_activity: None,
                    can_end: false,
                    end_action: None,
                }],
                CacheSummary::default(),
            );
            assert!(
                second.rows[0].cpu_percent.is_some(),
                "second sample computes CPU delta"
            );
            assert_eq!(second.total_cpu_percent, second.rows[0].cpu_percent);
        }
        assert_eq!(active_sampler_count(), before);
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
            sampled_at: Instant::now(),
            metric: MemoryMetric::Pss,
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
                    "SecretTaxReturn.pdf",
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
                    "mcp:ext",
                    ProcessKind::AssistantServer,
                    "Assistant server",
                    None,
                    None,
                    None,
                ),
            ],
            total_memory_bytes: 6 * 1024 * 1024,
            total_cpu_percent: Some(142.9),
            total_process_count: 3,
            caches: CacheSummary {
                host_total_memory_bytes: Some(16 << 30),
                host_available_memory_bytes: Some(8 << 30),
                logical_cpus: 8,
                ..CacheSummary::default()
            },
        };
        let ctx = ReportContext {
            app_name: "EVB Viewer Next".into(),
            app_version: "0.1.0".into(),
            app_commit: "abc123def456".into(),
            engine_version: Some("evb-engine 0.1.0".into()),
            screen_scale: 2.0,
            ui_scale: 1.0,
            gpu_device: Some("Test GPU".into()),
            gpu_driver: Some("Vulkan 1.3".into()),
            open_document_count: 1,
            open_document_pages: 42,
            open_document_bytes: 987_654,
        };
        let fmt = |b: u64| format!("{b} B");
        let report = format_report(&snap, &ctx, fmt);
        assert!(!report.contains("SecretTaxReturn.pdf"));
        assert!(report.contains("Document names omitted for privacy."));
        assert!(report.contains("commit abc123def456"));
        assert!(report.contains("Engine: evb-engine 0.1.0"));
        assert!(report.contains("Display scale: 2.00x"));
        assert!(report.contains("Graphics: Test GPU | Driver: Vulkan 1.3"));
        assert!(report.contains("Open documents: 1 (42 pages, 987654 B total)"));
        assert!(report.contains("Page reader (Document 1)"));
        assert!(report.contains("OCR (Document 1)"));
        assert!(report.contains("Memory: in the app | CPU: in the app"));
    }
}
