//! Process-wide macOS allocator regression tests for `#3276`.
#![cfg(target_os = "macos")]

use evb_native_support::allocator::EngineAllocator;
use std::hint::black_box;

#[global_allocator]
static ALLOCATOR: EngineAllocator = EngineAllocator;

#[repr(C)]
#[derive(Default)]
struct RusageInfoV4 {
    ri_uuid: [u8; 16],
    ri_user_time: u64,
    ri_system_time: u64,
    ri_pkg_idle_wkups: u64,
    ri_interrupt_wkups: u64,
    ri_pageins: u64,
    ri_wired_size: u64,
    ri_resident_size: u64,
    ri_phys_footprint: u64,
    ri_proc_start_abstime: u64,
    ri_proc_exit_abstime: u64,
    ri_child_user_time: u64,
    ri_child_system_time: u64,
    ri_child_pkg_idle_wkups: u64,
    ri_child_interrupt_wkups: u64,
    ri_child_pageins: u64,
    ri_child_elapsed_abstime: u64,
    ri_diskio_bytesread: u64,
    ri_diskio_byteswritten: u64,
    ri_cpu_time_qos_default: u64,
    ri_cpu_time_qos_maintenance: u64,
    ri_cpu_time_qos_background: u64,
    ri_cpu_time_qos_utility: u64,
    ri_cpu_time_qos_legacy: u64,
    ri_cpu_time_qos_user_initiated: u64,
    ri_cpu_time_qos_user_interactive: u64,
    ri_billed_system_time: u64,
    ri_serviced_system_time: u64,
    ri_logical_writes: u64,
    ri_lifetime_max_phys_footprint: u64,
    ri_instructions: u64,
    ri_cycles: u64,
    ri_billed_energy: u64,
    ri_serviced_energy: u64,
    ri_interval_max_phys_footprint: u64,
    ri_runnable_time: u64,
}

extern "C" {
    fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut RusageInfoV4) -> i32;
}

fn phys_footprint_mib() -> f64 {
    let mut info = RusageInfoV4::default();
    // SAFETY: proc_pid_rusage fills RusageInfoV4 for the current process.
    let rc = unsafe { proc_pid_rusage(libc::getpid(), 4, &mut info) };
    assert_eq!(rc, 0, "proc_pid_rusage failed");
    info.ri_phys_footprint as f64 / (1024.0 * 1024.0)
}

#[test]
fn large_alloc_zeroed_and_realloc_preserve_contents() {
    // alloc_zeroed >= 8 MiB returns zeroed pages.
    let zeroed = vec![0u8; 12 << 20];
    assert_eq!(zeroed[0], 0);
    assert_eq!(zeroed[zeroed.len() / 2], 0);
    assert_eq!(zeroed[zeroed.len() - 1], 0);
    drop(black_box(zeroed));

    // Grow below threshold (4 MiB) -> across threshold (12 MiB) -> mmap->mmap (24 MiB)
    // via mach_vm_copy, then shrink in-place (10 MiB, tail munmap) and below threshold (2 MiB).
    let pattern = |i: usize| ((i.wrapping_mul(31) ^ (i >> 11)) & 0xff) as u8;
    let mut buf = Vec::with_capacity(4 << 20);
    buf.extend((0..(4 << 20)).map(pattern));

    // 4 MiB -> 12 MiB (System -> mmap)
    buf.reserve_exact(8 << 20);
    for (i, &b) in buf.iter().enumerate() {
        assert_eq!(b, pattern(i), "mismatch after System->mmap at {i}");
    }
    buf.extend(((4 << 20)..(12 << 20)).map(pattern));

    // 12 MiB -> 24 MiB (mmap -> mmap via mach_vm_copy)
    buf.reserve_exact(12 << 20);
    for (i, &b) in buf.iter().enumerate() {
        assert_eq!(b, pattern(i), "mismatch after mmap->mmap at {i}");
    }
    buf.extend(((12 << 20)..(24 << 20)).map(pattern));

    // 24 MiB -> 10 MiB (mmap tail munmap shrink)
    buf.truncate(10 << 20);
    buf.shrink_to_fit();
    for (i, &b) in buf.iter().enumerate() {
        assert_eq!(b, pattern(i), "mismatch after mmap shrink at {i}");
    }

    // 10 MiB -> 2 MiB (mmap -> System)
    buf.truncate(2 << 20);
    buf.shrink_to_fit();
    for (i, &b) in buf.iter().enumerate() {
        assert_eq!(b, pattern(i), "mismatch after mmap->System at {i}");
    }
}

#[test]
fn repeated_large_doubling_decodes_leave_no_resident_growth() {
    let before = phys_footprint_mib();
    let mut after_first = 0.0;
    // Mirrors hayro-syntax's doubling Flate inflate (32 KiB -> 128 MiB) plus
    // 72 MiB CMYK->RGB conversion across 8 draws of a 24 MP CMYK image.
    for iter in 0..8 {
        let mut out = Vec::new();
        let mut cap = 32 * 1024;
        while cap <= 128 << 20 {
            out.resize(cap, 0);
            for off in (0..cap).step_by(4096) {
                out[off] = (iter as u8).wrapping_add((off >> 12) as u8);
            }
            cap *= 2;
        }
        let mut rgb = vec![0u8; 72 << 20];
        for off in (0..rgb.len()).step_by(4096) {
            rgb[off] = out[off];
        }
        drop(black_box(rgb));
        drop(black_box(out));
        if iter == 0 {
            after_first = phys_footprint_mib();
        }
    }
    let after_last = phys_footprint_mib();
    let total_kept = (after_last - before).max(0.0);
    let growth = (after_last - after_first).max(0.0);
    assert!(
        total_kept < 24.0 && growth < 16.0,
        "large decode buffers stayed resident on macOS: before={before:.1} MiB after_0={after_first:.1} MiB after_7={after_last:.1} MiB"
    );
}
