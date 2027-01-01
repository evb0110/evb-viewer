//! Process-wide macOS allocator retention regression test for `#3276`.
//!
//! Reads process-wide `ri_phys_footprint` and latches `return_freed_buffers()`,
//! so this file holds one test (matching `tests/allocator.rs`) and stays
//! independent of parallel test threads.
#![cfg(target_os = "macos")]

use evb_native_support::allocator::{EngineAllocator, MACOS_LARGE_MMAP_THRESHOLD};
use std::alloc::{alloc, dealloc, realloc, Layout};
use std::hint::black_box;
use std::mem::zeroed;
use std::ptr;

#[global_allocator]
static ALLOCATOR: EngineAllocator = EngineAllocator;

extern "C" {
    fn malloc_size(ptr: *const libc::c_void) -> libc::size_t;
}

fn phys_footprint_mib() -> f64 {
    // SAFETY: `libc::rusage_info_v2` is plain old data and matches `RUSAGE_INFO_V2`.
    let mut info: libc::rusage_info_v2 = unsafe { zeroed() };
    let rc = unsafe {
        libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V2, (&raw mut info).cast())
    };
    assert_eq!(rc, 0, "proc_pid_rusage failed");
    info.ri_phys_footprint as f64 / (1024.0 * 1024.0)
}

#[test]
fn repeated_large_doubling_decodes_leave_no_resident_growth() {
    // Allocate sub-threshold blocks BEFORE latching `return_freed_buffers()`:
    // they must stay on System without prematurely latching DISABLED, and must
    // cleanly deallocate or grow into mmap once `return_freed_buffers()` runs.
    // SAFETY: Each pointer is allocated, grown, and freed with matching layouts.
    unsafe {
        let pre_free_layout = Layout::from_size_align(4096, 16).unwrap();
        let pre_free = alloc(pre_free_layout);
        assert!(!pre_free.is_null());
        assert!(malloc_size(pre_free.cast()) >= 4096);
        *pre_free = 0xC1;

        let pre_grow_layout = Layout::from_size_align(64 << 10, 16).unwrap();
        let pre_grow = alloc(pre_grow_layout);
        assert!(!pre_grow.is_null());
        assert!(malloc_size(pre_grow.cast()) >= (64 << 10));
        ptr::write_bytes(pre_grow, 0x5E, 64 << 10);

        evb_native_support::allocator::return_freed_buffers();

        assert_eq!(*pre_free, 0xC1);
        dealloc(pre_free, pre_free_layout);

        let grown_size = MACOS_LARGE_MMAP_THRESHOLD;
        let grown = realloc(pre_grow, pre_grow_layout, grown_size);
        assert!(!grown.is_null());
        assert_eq!(
            malloc_size(grown.cast()),
            0,
            "pre-latch sub-threshold block must migrate to mmap when grown >= 8 MiB after return_freed_buffers()"
        );
        assert_eq!(grown.read(), 0x5E);
        assert_eq!(grown.add((64 << 10) - 1).read(), 0x5E);
        dealloc(grown, Layout::from_size_align(grown_size, 16).unwrap());
    }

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
    // Without EngineAllocator + return_freed_buffers() on macOS, this retains
    // > 900 MiB in MallocLargeCache. With 8 MiB mmap/munmap, only sub-8 MiB
    // intermediate steps may remain cached, and repeated draws add ~0 MiB.
    assert!(
        total_kept < 24.0 && growth < 16.0,
        "large decode buffers stayed resident on macOS: before={before:.1} MiB after_0={after_first:.1} MiB after_7={after_last:.1} MiB"
    );

    // Sub-threshold blocks (< 8 MiB) sit in libmalloc's MallocLargeCache until
    // `trim_allocator()` relieves zone pressure.
    let before_sub = phys_footprint_mib();
    let sub: Vec<_> = (0..16)
        .map(|i| {
            let mut block = vec![0u8; 4 << 20];
            for off in (0..block.len()).step_by(4096) {
                block[off] = (i as u8).wrapping_add((off >> 12) as u8);
            }
            block
        })
        .collect();
    drop(black_box(sub));
    evb_native_support::allocator::trim_allocator();
    let kept_sub = (phys_footprint_mib() - before_sub).max(0.0);
    assert!(
        kept_sub < 16.0,
        "{kept_sub:.1} MiB stayed resident after trimming 64 MiB of sub-threshold blocks on macOS"
    );
}
