//! Cross-platform OS process-tree memory and CPU sampling.
//!
//! - macOS: `proc_pid_rusage(..., RUSAGE_INFO_V2, ...)` (`ri_phys_footprint`, matching
//!   Activity Monitor's Memory column, plus Mach timebase user+system CPU time) and
//!   `proc_listchildpids` for descendant discovery.
//! - Linux: `/proc/<pid>/smaps_rollup` (`Pss:`, matching `smem`) with `/proc/<pid>/statm`
//!   (`resident - shared`) fallback, `/proc/<pid>/stat` (`utime + stime`) for CPU time,
//!   and `/proc/<pid>/task/*/children` (with `/proc/*/stat` PPID fallback) for descendants.
//! - Windows: `K32GetProcessMemoryInfo` with `PROCESS_MEMORY_COUNTERS_EX2::PrivateWorkingSetSize`
//!   (matching Task Manager's Private Working Set), falling back to `K32QueryWorkingSet`
//!   non-shared page count on older Windows 10 builds and `PrivateUsage` if VM read is denied;
//!   `GetProcessTimes` for CPU time; `CreateToolhelp32Snapshot` filtered by creation time
//!   for descendants.
//!
//! No threads, timers, or global state live here: callers invoke `sample_pids` only while
//! the Task Manager view is open and visible.

use std::collections::{HashMap, HashSet, VecDeque};

/// The exact OS memory metric reported in the Memory column tooltip and plain-text report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum MemoryMetric {
    /// macOS `rusage_info_v2.ri_phys_footprint` (Activity Monitor Memory).
    PhysFootprint,
    /// Windows Private Working Set (Task Manager Memory).
    PrivateWorkingSet,
    /// Windows fallback when VM read is unavailable (`PrivateUsage`).
    PrivateBytes,
    /// Linux `/proc/<pid>/smaps_rollup` Proportional Set Size (`Pss`).
    Pss,
    /// Linux fallback `/proc/<pid>/statm` (`resident - shared`).
    RssMinusShared,
}

impl MemoryMetric {
    /// Stable identifier used in diagnostic reports and localization key routing.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PhysFootprint => "phys_footprint",
            Self::PrivateWorkingSet => "private_working_set",
            Self::PrivateBytes => "private_bytes",
            Self::Pss => "pss",
            Self::RssMinusShared => "rss_minus_shared",
        }
    }

    pub const fn platform_default() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::PhysFootprint
        }
        #[cfg(windows)]
        {
            Self::PrivateWorkingSet
        }
        #[cfg(target_os = "linux")]
        {
            Self::Pss
        }
        #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
        {
            Self::RssMinusShared
        }
    }
}

/// Raw measurement for one OS process at a point in time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PidReading {
    pub memory_bytes: u64,
    pub cpu_time_ns: u128,
    pub metric: MemoryMetric,
}

/// Captures descendant PIDs of `roots` and samples every discovered process once.
pub struct SystemSnapshot {
    children_by_parent: HashMap<u32, Vec<u32>>,
    readings: HashMap<u32, PidReading>,
}

impl SystemSnapshot {
    /// Samples `roots` and all of their descendants. Each PID is queried at most once.
    pub fn capture(roots: &[u32]) -> Self {
        let children_by_parent = discover_children(roots);
        let mut all_pids = HashSet::new();
        let mut queue = VecDeque::new();
        for &root in roots {
            if root != 0 && all_pids.insert(root) {
                queue.push_back(root);
            }
        }
        while let Some(pid) = queue.pop_front() {
            if let Some(children) = children_by_parent.get(&pid) {
                for &child in children {
                    if child != 0 && all_pids.insert(child) {
                        queue.push_back(child);
                    }
                }
            }
        }
        let mut readings = HashMap::with_capacity(all_pids.len());
        for pid in all_pids {
            if let Some(reading) = read_pid(pid) {
                readings.insert(pid, reading);
            }
        }
        Self {
            children_by_parent,
            readings,
        }
    }

    /// Collects `root` plus all reachable descendants not in `stop_at`, preserving
    /// disjoint ownership when another tracked row owns a child subtree.
    pub fn collect_subtree(&self, root: u32, stop_at: &HashSet<u32>) -> Vec<u32> {
        if root == 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut queue = VecDeque::new();
        if seen.insert(root) {
            queue.push_back(root);
        }
        while let Some(pid) = queue.pop_front() {
            out.push(pid);
            if let Some(children) = self.children_by_parent.get(&pid) {
                for &child in children {
                    if child != 0 && !stop_at.contains(&child) && seen.insert(child) {
                        queue.push_back(child);
                    }
                }
            }
        }
        out
    }

    pub fn reading(&self, pid: u32) -> Option<PidReading> {
        self.readings.get(&pid).copied()
    }
}

/// Platform-specific direct child discovery starting from `roots`.
fn discover_children(roots: &[u32]) -> HashMap<u32, Vec<u32>> {
    #[cfg(target_os = "macos")]
    {
        macos::discover_children(roots)
    }
    #[cfg(target_os = "linux")]
    {
        linux::discover_children(roots)
    }
    #[cfg(windows)]
    {
        windows::discover_children(roots)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        let _ = roots;
        HashMap::new()
    }
}

/// Platform-specific single-PID memory and cumulative CPU time measurement.
pub fn read_pid(pid: u32) -> Option<PidReading> {
    if pid == 0 {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        macos::read_pid(pid)
    }
    #[cfg(target_os = "linux")]
    {
        linux::read_pid(pid)
    }
    #[cfg(windows)]
    {
        windows::read_pid(pid)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        let _ = pid;
        None
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::{MemoryMetric, PidReading};
    use std::{
        collections::{HashMap, HashSet, VecDeque},
        mem::{size_of, zeroed},
        sync::OnceLock,
    };

    #[repr(C)]
    struct MachTimebaseInfo {
        numer: u32,
        denom: u32,
    }

    unsafe extern "C" {
        fn mach_timebase_info(info: *mut MachTimebaseInfo) -> libc::c_int;
        fn proc_pid_rusage(
            pid: libc::c_int,
            flavor: libc::c_int,
            buffer: *mut libc::c_void,
        ) -> libc::c_int;
        fn proc_listchildpids(
            ppid: libc::pid_t,
            buffer: *mut libc::c_void,
            buffersize: libc::c_int,
        ) -> libc::c_int;
    }

    fn timebase() -> (u128, u128) {
        static TIMEBASE: OnceLock<(u128, u128)> = OnceLock::new();
        *TIMEBASE.get_or_init(|| {
            let mut info = MachTimebaseInfo { numer: 1, denom: 1 };
            // SAFETY: `info` is a valid aligned pointer to `MachTimebaseInfo`.
            let rc = unsafe { mach_timebase_info(&raw mut info) };
            if rc == 0 && info.denom > 0 {
                (u128::from(info.numer), u128::from(info.denom))
            } else {
                (1, 1)
            }
        })
    }

    fn direct_children(ppid: u32) -> Vec<u32> {
        let Ok(ppid_t) = libc::pid_t::try_from(ppid) else {
            return Vec::new();
        };
        // First call with NULL buffer returns the current number of direct children.
        // SAFETY: NULL buffer with size 0 queries the count per libproc.h.
        let count_hint = unsafe { proc_listchildpids(ppid_t, std::ptr::null_mut(), 0) };
        if count_hint <= 0 {
            return Vec::new();
        }
        let capacity = (count_hint as usize).saturating_add(16);
        let mut buf: Vec<libc::pid_t> = vec![0; capacity];
        let buf_bytes =
            match libc::c_int::try_from(buf.len().saturating_mul(size_of::<libc::pid_t>())) {
                Ok(bytes) => bytes,
                Err(_) => return Vec::new(),
            };
        // SAFETY: `buf` is writable for `buf_bytes` bytes.
        let written_count =
            unsafe { proc_listchildpids(ppid_t, buf.as_mut_ptr().cast(), buf_bytes) };
        if written_count <= 0 {
            return Vec::new();
        }
        let len = (written_count as usize).min(buf.len());
        buf[..len]
            .iter()
            .copied()
            .filter_map(|pid| u32::try_from(pid).ok().filter(|&p| p > 0 && p != ppid))
            .collect()
    }

    pub(super) fn discover_children(roots: &[u32]) -> HashMap<u32, Vec<u32>> {
        let mut map = HashMap::new();
        let mut seen = HashSet::new();
        let mut queue = VecDeque::new();
        for &root in roots {
            if root != 0 && seen.insert(root) {
                queue.push_back(root);
            }
        }
        while let Some(pid) = queue.pop_front() {
            let children = direct_children(pid);
            for &child in &children {
                if seen.insert(child) {
                    queue.push_back(child);
                }
            }
            if !children.is_empty() {
                map.insert(pid, children);
            }
        }
        map
    }

    pub(super) fn read_pid(pid: u32) -> Option<PidReading> {
        let pid_i = libc::c_int::try_from(pid).ok()?;
        // SAFETY: `rusage_info_v2` is plain old data; zeroing initializes all fields.
        let mut info: libc::rusage_info_v2 = unsafe { zeroed() };
        // SAFETY: `info` matches `RUSAGE_INFO_V2` layout.
        let rc = unsafe {
            proc_pid_rusage(
                pid_i,
                libc::RUSAGE_INFO_V2,
                (&raw mut info).cast::<libc::c_void>(),
            )
        };
        if rc != 0 {
            return None;
        }
        let (numer, denom) = timebase();
        let ticks = u128::from(info.ri_user_time).saturating_add(u128::from(info.ri_system_time));
        let cpu_time_ns = ticks.saturating_mul(numer) / denom;
        Some(PidReading {
            memory_bytes: info.ri_phys_footprint,
            cpu_time_ns,
            metric: MemoryMetric::PhysFootprint,
        })
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{MemoryMetric, PidReading};
    use std::{
        collections::{HashMap, HashSet, VecDeque},
        fs,
        sync::OnceLock,
    };

    fn page_size() -> u64 {
        static PAGE_SIZE: OnceLock<u64> = OnceLock::new();
        *PAGE_SIZE.get_or_init(|| {
            // SAFETY: `sysconf(_SC_PAGESIZE)` has no preconditions.
            let val = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
            u64::try_from(val).ok().filter(|&v| v > 0).unwrap_or(4096)
        })
    }

    fn clk_tck() -> u128 {
        static CLK_TCK: OnceLock<u128> = OnceLock::new();
        *CLK_TCK.get_or_init(|| {
            // SAFETY: `sysconf(_SC_CLK_TCK)` has no preconditions.
            let val = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
            u128::try_from(val).ok().filter(|&v| v > 0).unwrap_or(100)
        })
    }

    /// Reads direct children from `/proc/<pid>/task/*/children`. Returns `None` if
    /// the kernel does not expose `children` files (`CONFIG_PROC_CHILDREN=n`).
    fn direct_children_fast(pid: u32) -> Option<Vec<u32>> {
        let tasks = fs::read_dir(format!("/proc/{pid}/task")).ok()?;
        let mut children = Vec::new();
        let mut saw_children_file = false;
        for entry in tasks.flatten() {
            let path = entry.path().join("children");
            match fs::read_to_string(&path) {
                Ok(text) => {
                    saw_children_file = true;
                    for token in text.split_whitespace() {
                        if let Ok(child) = token.parse::<u32>()
                            && child != 0
                            && child != pid
                        {
                            children.push(child);
                        }
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => continue,
            }
        }
        saw_children_file.then_some(children)
    }

    /// Fallback: builds the full PPID -> children map by scanning `/proc/[0-9]*/stat`.
    fn scan_all_ppids() -> HashMap<u32, Vec<u32>> {
        let mut map: HashMap<u32, Vec<u32>> = HashMap::new();
        let Ok(entries) = fs::read_dir("/proc") else {
            return map;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(pid) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            let Ok(stat) = fs::read_to_string(entry.path().join("stat")) else {
                continue;
            };
            if let Some(ppid) = parse_stat_ppid(&stat)
                && ppid != 0
                && ppid != pid
            {
                map.entry(ppid).or_default().push(pid);
            }
        }
        map
    }

    pub(super) fn discover_children(roots: &[u32]) -> HashMap<u32, Vec<u32>> {
        let mut map = HashMap::new();
        let mut seen = HashSet::new();
        let mut queue = VecDeque::new();
        for &root in roots {
            if root != 0 && seen.insert(root) {
                queue.push_back(root);
            }
        }
        while let Some(pid) = queue.pop_front() {
            match direct_children_fast(pid) {
                Some(children) => {
                    for &child in &children {
                        if seen.insert(child) {
                            queue.push_back(child);
                        }
                    }
                    if !children.is_empty() {
                        map.insert(pid, children);
                    }
                }
                None => {
                    // Kernel lacks /proc/<pid>/task/*/children; fall back to one /proc scan.
                    return scan_all_ppids();
                }
            }
        }
        map
    }

    pub(super) fn parse_smaps_rollup_pss(text: &str) -> Option<u64> {
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("Pss:") {
                let kib: u64 = rest.split_whitespace().next()?.parse().ok()?;
                return Some(kib.saturating_mul(1024));
            }
        }
        None
    }

    pub(super) fn parse_statm_private(text: &str, page_size: u64) -> Option<u64> {
        let mut fields = text.split_whitespace();
        let _size: u64 = fields.next()?.parse().ok()?;
        let resident: u64 = fields.next()?.parse().ok()?;
        let shared: u64 = fields.next()?.parse().ok()?;
        Some(resident.saturating_sub(shared).saturating_mul(page_size))
    }

    pub(super) fn parse_stat_ppid(stat: &str) -> Option<u32> {
        let after_comm = stat.rsplit_once(')')?.1;
        // Fields after `)`: 0=state, 1=ppid
        after_comm.split_whitespace().nth(1)?.parse().ok()
    }

    pub(super) fn parse_stat_cpu_ticks(stat: &str) -> Option<u64> {
        let after_comm = stat.rsplit_once(')')?.1;
        // Fields after `)`: 0=state, ..., 11=utime (field 14), 12=stime (field 15).
        let mut fields = after_comm.split_whitespace();
        let utime: u64 = fields.nth(11)?.parse().ok()?;
        let stime: u64 = fields.next()?.parse().ok()?;
        Some(utime.saturating_add(stime))
    }

    pub(super) fn read_pid(pid: u32) -> Option<PidReading> {
        let (memory_bytes, metric) = fs::read_to_string(format!("/proc/{pid}/smaps_rollup"))
            .ok()
            .and_then(|text| parse_smaps_rollup_pss(&text).map(|b| (b, MemoryMetric::Pss)))
            .or_else(|| {
                let text = fs::read_to_string(format!("/proc/{pid}/statm")).ok()?;
                let bytes = parse_statm_private(&text, page_size())?;
                Some((bytes, MemoryMetric::RssMinusShared))
            })?;
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let ticks = parse_stat_cpu_ticks(&stat)?;
        let cpu_time_ns = u128::from(ticks).saturating_mul(1_000_000_000) / clk_tck();
        Some(PidReading {
            memory_bytes,
            cpu_time_ns,
            metric,
        })
    }

    #[cfg(test)]
    pub(super) mod parse_tests {
        use super::*;

        #[test]
        fn parses_smaps_rollup_statm_and_stat_with_parens_in_comm() {
            let smaps = "55c8-7fff ---p 00000000 00:00 0 [rollup]\nRss:               12340 kB\nPss:                9120 kB\n";
            assert_eq!(parse_smaps_rollup_pss(smaps), Some(9120 * 1024));
            assert_eq!(
                parse_statm_private("1000 500 120 1 0 300 0", 4096),
                Some(380 * 4096)
            );
            let stat = "4242 (evb (viewer) 1) S 100 4242 100 0 -1 4194304 10 0 0 0 150 45 0 0 20 0 4 0 999";
            assert_eq!(parse_stat_ppid(stat), Some(100));
            assert_eq!(parse_stat_cpu_ticks(stat), Some(195));
        }
    }
}

#[cfg(windows)]
mod windows {
    use super::{MemoryMetric, PidReading};
    use std::{
        collections::{HashMap, HashSet, VecDeque},
        mem::{size_of, zeroed},
        sync::OnceLock,
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            ProcessStatus::{
                K32GetProcessMemoryInfo, K32QueryWorkingSet, PROCESS_MEMORY_COUNTERS,
                PROCESS_MEMORY_COUNTERS_EX, PROCESS_MEMORY_COUNTERS_EX2,
            },
            SystemInformation::{GetSystemInfo, SYSTEM_INFO},
            Threading::{
                GetProcessTimes, OpenProcess, PROCESS_QUERY_INFORMATION,
                PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
            },
        },
    };

    struct OwnedHandle(HANDLE);

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                // SAFETY: `self.0` is an owned Win32 handle.
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    fn open_process(pid: u32, access: u32) -> Option<OwnedHandle> {
        // SAFETY: `OpenProcess` takes plain flags and returns NULL on failure.
        let handle = unsafe { OpenProcess(access, 0, pid) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            None
        } else {
            Some(OwnedHandle(handle))
        }
    }

    fn filetime_to_u64(ft: FILETIME) -> u64 {
        (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)
    }

    fn page_size() -> u64 {
        static PAGE_SIZE: OnceLock<u64> = OnceLock::new();
        *PAGE_SIZE.get_or_init(|| {
            // SAFETY: `SYSTEM_INFO` is POD.
            let mut info: SYSTEM_INFO = unsafe { zeroed() };
            // SAFETY: valid pointer to `SYSTEM_INFO`.
            unsafe { GetSystemInfo(&raw mut info) };
            u64::from(info.dwPageSize).max(4096)
        })
    }

    fn process_creation_time(pid: u32) -> Option<u64> {
        let handle = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
        let (mut creation, mut exit, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        // SAFETY: valid handle and aligned `FILETIME` pointers.
        let ok = unsafe {
            GetProcessTimes(
                handle.0,
                &raw mut creation,
                &raw mut exit,
                &raw mut kernel,
                &raw mut user,
            )
        };
        (ok != 0).then(|| filetime_to_u64(creation))
    }

    pub(super) fn discover_children(roots: &[u32]) -> HashMap<u32, Vec<u32>> {
        // SAFETY: `TH32CS_SNAPPROCESS` with pid 0 snapshots all processes.
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot == INVALID_HANDLE_VALUE || snapshot.is_null() {
            return HashMap::new();
        }
        let _guard = OwnedHandle(snapshot);
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut raw: HashMap<u32, Vec<u32>> = HashMap::new();
        // SAFETY: `entry.dwSize` is initialized as required by Win32.
        if unsafe { Process32FirstW(snapshot, &raw mut entry) } != 0 {
            loop {
                if entry.th32ProcessID != 0
                    && entry.th32ParentProcessID != 0
                    && entry.th32ProcessID != entry.th32ParentProcessID
                {
                    raw.entry(entry.th32ParentProcessID)
                        .or_default()
                        .push(entry.th32ProcessID);
                }
                if unsafe { Process32NextW(snapshot, &raw mut entry) } == 0 {
                    break;
                }
            }
        }
        // Only verify creation times along subtrees rooted at `roots`, avoiding opening
        // hundreds of unrelated system processes on every 1-second tick.
        let mut created: HashMap<u32, Option<u64>> = HashMap::new();
        let mut map: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut seen = HashSet::new();
        let mut queue = VecDeque::new();
        for &root in roots {
            if root != 0 && seen.insert(root) {
                queue.push_back(root);
            }
        }
        while let Some(ppid) = queue.pop_front() {
            let Some(children) = raw.get(&ppid) else {
                continue;
            };
            let parent_t = *created
                .entry(ppid)
                .or_insert_with(|| process_creation_time(ppid));
            let mut verified = Vec::new();
            for &pid in children {
                // Guard against Windows PID reuse: a true child cannot predate its parent.
                let child_t = *created
                    .entry(pid)
                    .or_insert_with(|| process_creation_time(pid));
                if let (Some(pt), Some(ct)) = (parent_t, child_t)
                    && ct < pt
                {
                    continue;
                }
                verified.push(pid);
                if seen.insert(pid) {
                    queue.push_back(pid);
                }
            }
            if !verified.is_empty() {
                map.insert(ppid, verified);
            }
        }
        map
    }

    /// Queries Private Working Set via `K32QueryWorkingSet` for older Windows 10 builds
    /// that do not yet recognize `PROCESS_MEMORY_COUNTERS_EX2`.
    fn query_private_working_set_fallback(pid: u32) -> Option<u64> {
        let handle = open_process(pid, PROCESS_QUERY_INFORMATION | PROCESS_VM_READ)?;
        // First buffer starts at 16,384 pages (~64 MiB working set) and grows if needed.
        let mut entries_cap: usize = 16_384;
        for _ in 0..5 {
            // Layout of `PSAPI_WORKING_SET_INFORMATION`: `NumberOfEntries: usize` followed by
            // `WorkingSetInfo: [usize; N]`, where bit 8 (`0x100`) is the `Shared` bit.
            let mut buf = vec![0usize; 1 + entries_cap];
            let bytes = u32::try_from(buf.len().saturating_mul(size_of::<usize>())).ok()?;
            // SAFETY: `buf` is writable for `bytes` bytes.
            let ok = unsafe { K32QueryWorkingSet(handle.0, buf.as_mut_ptr().cast(), bytes) };
            let count = buf[0];
            if ok != 0 {
                let len = count.min(entries_cap);
                let private_pages = buf[1..=len]
                    .iter()
                    .filter(|&&flags| (flags & 0x100) == 0)
                    .count() as u64;
                return Some(private_pages.saturating_mul(page_size()));
            }
            if count > entries_cap {
                entries_cap = count.saturating_add(4096);
            } else {
                return None;
            }
        }
        None
    }

    pub(super) fn read_pid(pid: u32) -> Option<PidReading> {
        let handle = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
        let (mut creation, mut exit, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        // SAFETY: valid handle and aligned `FILETIME` pointers.
        if unsafe {
            GetProcessTimes(
                handle.0,
                &raw mut creation,
                &raw mut exit,
                &raw mut kernel,
                &raw mut user,
            )
        } == 0
        {
            return None;
        }
        let cpu_100ns =
            u128::from(filetime_to_u64(kernel)).saturating_add(u128::from(filetime_to_u64(user)));
        let cpu_time_ns = cpu_100ns.saturating_mul(100);

        // Preferred: Windows 10 22H2 / Windows 11 `PROCESS_MEMORY_COUNTERS_EX2::PrivateWorkingSetSize`.
        let mut ex2 = PROCESS_MEMORY_COUNTERS_EX2 {
            cb: size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
            ..Default::default()
        };
        // SAFETY: `ex2.cb` identifies `PROCESS_MEMORY_COUNTERS_EX2` to `K32GetProcessMemoryInfo`.
        if unsafe {
            K32GetProcessMemoryInfo(
                handle.0,
                (&raw mut ex2).cast::<PROCESS_MEMORY_COUNTERS>(),
                ex2.cb,
            )
        } != 0
        {
            return Some(PidReading {
                memory_bytes: ex2.PrivateWorkingSetSize as u64,
                cpu_time_ns,
                metric: MemoryMetric::PrivateWorkingSet,
            });
        }

        // Older Windows 10 fallback: exact private working set via `K32QueryWorkingSet`.
        if let Some(pws) = query_private_working_set_fallback(pid) {
            return Some(PidReading {
                memory_bytes: pws,
                cpu_time_ns,
                metric: MemoryMetric::PrivateWorkingSet,
            });
        }

        // Last-resort fallback when VM read is denied: `PrivateUsage` (private commit bytes).
        let mut ex = PROCESS_MEMORY_COUNTERS_EX {
            cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        // SAFETY: `ex.cb` identifies `PROCESS_MEMORY_COUNTERS_EX`.
        if unsafe {
            K32GetProcessMemoryInfo(
                handle.0,
                (&raw mut ex).cast::<PROCESS_MEMORY_COUNTERS>(),
                ex.cb,
            )
        } != 0
        {
            return Some(PidReading {
                memory_bytes: ex.PrivateUsage as u64,
                cpu_time_ns,
                metric: MemoryMetric::PrivateBytes,
            });
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_current_process_memory_and_cpu() {
        let pid = std::process::id();
        let reading = read_pid(pid).expect("current process must be readable");
        assert!(
            reading.memory_bytes > 0,
            "current process footprint must be positive"
        );
        // Burn a tiny amount of CPU so a second reading is non-decreasing.
        let mut acc = 0u64;
        for i in 0..200_000u64 {
            acc = acc.wrapping_add(i.wrapping_mul(31));
        }
        std::hint::black_box(acc);
        let second = read_pid(pid).expect("second reading");
        assert!(second.cpu_time_ns >= reading.cpu_time_ns);
    }

    #[cfg(unix)]
    #[test]
    fn discovers_child_and_grandchild_subtrees_without_double_counting() {
        use std::{
            io::{BufRead, BufReader},
            process::{Command, Stdio},
        };

        let mut child = Command::new("/bin/sh")
            .args(["-c", "sleep 30 & echo $!; wait"])
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn child shell");
        let child_pid = child.id();
        let stdout = child.stdout.take().expect("piped stdout");
        let mut line = String::new();
        BufReader::new(stdout)
            .read_line(&mut line)
            .expect("read grandchild pid");
        let grandchild_pid: u32 = line.trim().parse().expect("grandchild pid");

        let self_pid = std::process::id();
        let snapshot = SystemSnapshot::capture(&[self_pid, child_pid]);

        let child_tree = snapshot.collect_subtree(child_pid, &HashSet::new());
        assert!(
            child_tree.contains(&child_pid) && child_tree.contains(&grandchild_pid),
            "expected child ({child_pid}) and grandchild ({grandchild_pid}) in {child_tree:?}"
        );

        let mut claimed = HashSet::new();
        claimed.insert(child_pid);
        let self_tree = snapshot.collect_subtree(self_pid, &claimed);
        assert!(self_tree.contains(&self_pid));
        assert!(
            !self_tree.contains(&child_pid) && !self_tree.contains(&grandchild_pid),
            "claimed child subtree must not be double-counted under parent: {self_tree:?}"
        );

        // Cleanup child and grandchild.
        // SAFETY: sending SIGKILL to our own test child and grandchild PIDs.
        unsafe {
            libc::kill(grandchild_pid as libc::pid_t, libc::SIGKILL);
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}
