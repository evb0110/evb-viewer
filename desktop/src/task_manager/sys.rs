//! Memory and processor use of the app's own process tree. Nothing here signals a process.
//!
//! - macOS: `proc_pid_rusage` (`ri_phys_footprint`, as Activity Monitor) and `proc_listchildpids`.
//! - Linux: `/proc/<pid>/smaps_rollup` (`Pss`, as `smem`), `stat` and `task/*/children`.
//! - Windows: private working set (as Task Manager), `GetProcessTimes` and a toolhelp snapshot.

use std::collections::{HashMap, HashSet};

/// What the Memory column shows, for the report.
pub const MEMORY_METRIC: &str = if cfg!(target_os = "macos") {
    "phys_footprint"
} else if cfg!(windows) {
    "private_working_set"
} else {
    "pss"
};

/// Raw measurement for one OS process at a point in time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PidReading {
    pub memory_bytes: u64,
    pub cpu_time_ns: u128,
}

/// The processes below some roots, each read once. A process that ended meanwhile has no reading.
pub struct SystemSnapshot {
    children: HashMap<u32, Vec<u32>>,
    readings: HashMap<u32, PidReading>,
}

impl SystemSnapshot {
    pub fn capture(roots: impl Iterator<Item = u32>) -> Self {
        let mut children_of = os::children();
        let mut children = HashMap::new();
        let mut readings = HashMap::new();
        let mut queue: Vec<u32> = roots.collect();
        while let Some(pid) = queue.pop() {
            if children.contains_key(&pid) {
                continue;
            }
            if let Some(reading) = os::read_pid(pid) {
                readings.insert(pid, reading);
            }
            let found = children_of(pid);
            queue.extend(&found);
            children.insert(pid, found);
        }
        Self { children, readings }
    }

    /// `root` and its descendants, without the subtrees of `stop_at`: other rows own those.
    pub fn collect_subtree(&self, root: u32, stop_at: &HashSet<u32>) -> HashSet<u32> {
        let mut out = HashSet::new();
        let mut queue = vec![root];
        while let Some(pid) = queue.pop() {
            if out.insert(pid) {
                let children = self.children.get(&pid).into_iter().flatten();
                queue.extend(children.filter(|child| !stop_at.contains(child)));
            }
        }
        out
    }

    pub fn reading(&self, pid: u32) -> Option<PidReading> {
        self.readings.get(&pid).copied()
    }
}

/// The memory of one process, when it can be read.
pub fn memory(pid: u32) -> Option<u64> {
    os::read_pid(pid).map(|reading| reading.memory_bytes)
}

#[cfg(target_os = "macos")]
mod os {
    use super::PidReading;
    use std::{mem::zeroed, sync::OnceLock};

    /// Mach ticks to nanoseconds, as numerator and denominator.
    #[allow(deprecated)] // libc points at the `mach2` crate for this one call.
    fn timebase() -> (u128, u128) {
        static TIMEBASE: OnceLock<(u128, u128)> = OnceLock::new();
        *TIMEBASE.get_or_init(|| {
            let mut info = libc::mach_timebase_info { numer: 1, denom: 1 };
            // SAFETY: `info` is a valid pointer. The call cannot fail for one.
            unsafe { libc::mach_timebase_info(&raw mut info) };
            (info.numer.into(), info.denom.into())
        })
    }

    pub(super) fn children() -> impl FnMut(u32) -> Vec<u32> {
        |parent| {
            let Ok(parent) = libc::pid_t::try_from(parent) else {
                return Vec::new();
            };
            // SAFETY: a null buffer asks for the number of children.
            let hint = unsafe { libc::proc_listchildpids(parent, std::ptr::null_mut(), 0) };
            // Room for children started between the two calls.
            let mut pids: Vec<libc::pid_t> = vec![0; usize::try_from(hint).unwrap_or(0) + 16];
            // SAFETY: `pids` is writable for the length given.
            let count = unsafe {
                libc::proc_listchildpids(
                    parent,
                    pids.as_mut_ptr().cast(),
                    size_of_val(pids.as_slice()) as libc::c_int,
                )
            };
            pids.truncate(usize::try_from(count).unwrap_or(0));
            pids.into_iter()
                .filter_map(|pid| u32::try_from(pid).ok())
                .collect()
        }
    }

    pub(super) fn read_pid(pid: u32) -> Option<PidReading> {
        let pid = libc::c_int::try_from(pid).ok()?;
        // SAFETY: `rusage_info_v2` is plain old data.
        let mut info: libc::rusage_info_v2 = unsafe { zeroed() };
        // SAFETY: `info` has the layout `RUSAGE_INFO_V2` asks for.
        let failed = unsafe {
            libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V2, (&raw mut info).cast()) != 0
        };
        if failed {
            return None;
        }
        let (numer, denom) = timebase();
        let ticks = u128::from(info.ri_user_time) + u128::from(info.ri_system_time);
        Some(PidReading {
            memory_bytes: info.ri_phys_footprint,
            cpu_time_ns: ticks * numer / denom,
        })
    }
}

#[cfg(target_os = "linux")]
mod os {
    use super::PidReading;
    use std::fs;

    /// Each thread lists the children it started.
    pub(super) fn children() -> impl FnMut(u32) -> Vec<u32> {
        |parent| {
            let Ok(tasks) = fs::read_dir(format!("/proc/{parent}/task")) else {
                return Vec::new();
            };
            tasks
                .flatten()
                .filter_map(|task| fs::read_to_string(task.path().join("children")).ok())
                .flat_map(|text| {
                    text.split_whitespace()
                        .filter_map(|pid| pid.parse().ok())
                        .collect::<Vec<u32>>()
                })
                .collect()
        }
    }

    fn parse_pss(rollup: &str) -> Option<u64> {
        let pss = rollup.lines().find_map(|line| line.strip_prefix("Pss:"))?;
        let kib: u64 = pss.split_whitespace().next()?.parse().ok()?;
        Some(kib * 1024)
    }

    /// `utime + stime`. The process name before the last `)` may hold spaces and parentheses.
    fn parse_cpu_ticks(stat: &str) -> Option<u64> {
        let mut fields = stat.rsplit_once(')')?.1.split_whitespace().skip(11);
        let user: u64 = fields.next()?.parse().ok()?;
        let system: u64 = fields.next()?.parse().ok()?;
        Some(user + system)
    }

    pub(super) fn read_pid(pid: u32) -> Option<PidReading> {
        let rollup = fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).ok()?;
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // SAFETY: `sysconf` has no preconditions.
        let hertz = u128::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok()?;
        Some(PidReading {
            memory_bytes: parse_pss(&rollup)?,
            cpu_time_ns: u128::from(parse_cpu_ticks(&stat)?) * 1_000_000_000 / hertz,
        })
    }

    #[test]
    fn parses_smaps_rollup_and_stat_with_parens_in_the_name() {
        let rollup = "55c8-7fff ---p 00000000 00:00 0 [rollup]\nRss:               12340 kB\nPss:                9120 kB\nPss_Dirty:          1 kB\n";
        assert_eq!(parse_pss(rollup), Some(9120 * 1024));
        let stat =
            "4242 (evb (viewer) 1) S 100 4242 100 0 -1 4194304 10 0 0 0 150 45 0 0 20 0 4 0 999";
        assert_eq!(parse_cpu_ticks(stat), Some(195));
    }
}

#[cfg(windows)]
mod os {
    use super::PidReading;
    use std::{
        collections::HashMap,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    };
    use windows_sys::Win32::{
        Foundation::{FILETIME, INVALID_HANDLE_VALUE},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            ProcessStatus::{
                K32GetProcessMemoryInfo, K32QueryWorkingSet, PROCESS_MEMORY_COUNTERS_EX2,
            },
            SystemInformation::{GetSystemInfo, SYSTEM_INFO},
            Threading::{
                GetProcessTimes, OpenProcess, PROCESS_QUERY_INFORMATION,
                PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
            },
        },
    };

    fn open_process(pid: u32, access: u32) -> Option<OwnedHandle> {
        // SAFETY: plain values in, a null handle on failure.
        let handle = unsafe { OpenProcess(access, 0, pid) };
        // SAFETY: a fresh handle that nothing else owns.
        (!handle.is_null()).then(|| unsafe { OwnedHandle::from_raw_handle(handle) })
    }

    /// When the process started and the processor time it used, in 100 ns.
    fn times(process: &OwnedHandle) -> Option<(u64, u64)> {
        let mut times = [FILETIME::default(); 4];
        let [created, exited, kernel, user] = &mut times;
        // SAFETY: an open handle and four valid pointers.
        let ok = unsafe { GetProcessTimes(process.as_raw_handle(), created, exited, kernel, user) };
        let [created, _, kernel, user] =
            times.map(|t| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime));
        (ok != 0).then_some((created, kernel + user))
    }

    /// Every process by the parent id it was started with.
    fn by_parent() -> HashMap<u32, Vec<u32>> {
        let mut found: HashMap<u32, Vec<u32>> = HashMap::new();
        // SAFETY: process id 0 asks for every process.
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return found;
        }
        // SAFETY: a fresh handle that nothing else owns.
        let _close = unsafe { OwnedHandle::from_raw_handle(snapshot) };
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        // SAFETY: `entry.dwSize` is set, as both calls require.
        let mut more = unsafe { Process32FirstW(snapshot, &raw mut entry) };
        while more != 0 {
            found
                .entry(entry.th32ParentProcessID)
                .or_default()
                .push(entry.th32ProcessID);
            // SAFETY: as above.
            more = unsafe { Process32NextW(snapshot, &raw mut entry) };
        }
        found
    }

    pub(super) fn children() -> impl FnMut(u32) -> Vec<u32> {
        let mut all = by_parent();
        move |parent| {
            let created = |pid| {
                let process = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
                Some(times(&process)?.0)
            };
            let (Some(mut pids), Some(started)) = (all.remove(&parent), created(parent)) else {
                return Vec::new();
            };
            // Windows reuses process ids: a real child is not older than its parent.
            pids.retain(|&pid| created(pid).is_some_and(|child| child >= started));
            pids
        }
    }

    /// Counts the private pages, for Windows 10 builds without `PROCESS_MEMORY_COUNTERS_EX2`.
    fn count_private_pages(pid: u32) -> Option<u64> {
        let process = open_process(pid, PROCESS_QUERY_INFORMATION | PROCESS_VM_READ)?;
        // `PSAPI_WORKING_SET_INFORMATION`: the number of entries, then one word for each page.
        let mut buffer = vec![0usize; 16_384];
        // The working set can grow between the calls.
        for _ in 0..5 {
            let bytes = u32::try_from(size_of_val(buffer.as_slice())).ok()?;
            // SAFETY: `buffer` is writable for `bytes` bytes.
            let ok = unsafe {
                K32QueryWorkingSet(process.as_raw_handle(), buffer.as_mut_ptr().cast(), bytes)
            };
            let count = buffer[0];
            if ok != 0 {
                const SHARED: usize = 1 << 8;
                let pages = buffer[1..].iter().take(count);
                let private = pages.filter(|&&page| page & SHARED == 0).count();
                let mut system = SYSTEM_INFO::default();
                // SAFETY: a valid pointer.
                unsafe { GetSystemInfo(&raw mut system) };
                return Some(private as u64 * u64::from(system.dwPageSize));
            }
            if count < buffer.len() {
                return None;
            }
            buffer.resize(count + 4096, 0);
        }
        None
    }

    pub(super) fn read_pid(pid: u32) -> Option<PidReading> {
        let process = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
        let (_, cpu) = times(&process)?;
        let mut memory = PROCESS_MEMORY_COUNTERS_EX2 {
            cb: size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
            ..Default::default()
        };
        // SAFETY: `memory.cb` names the structure given.
        let ok = unsafe {
            K32GetProcessMemoryInfo(process.as_raw_handle(), (&raw mut memory).cast(), memory.cb)
        };
        // An older build may accept the larger structure and leave its new fields empty.
        let memory_bytes = if ok != 0 && memory.PrivateWorkingSetSize != 0 {
            memory.PrivateWorkingSetSize as u64
        } else {
            count_private_pages(pid)?
        };
        Some(PidReading {
            memory_bytes,
            cpu_time_ns: u128::from(cpu) * 100,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_current_process_memory_and_cpu() {
        let pid = std::process::id();
        let reading = os::read_pid(pid).expect("current process must be readable");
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
        let second = os::read_pid(pid).expect("second reading");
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
        let snapshot = SystemSnapshot::capture([self_pid, child_pid].into_iter());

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

        let ended = SystemSnapshot::capture([child_pid].into_iter());
        assert_eq!(ended.reading(child_pid), None);
    }
}
