//! Functional, boundary, over-page alignment, and concurrency tests for
//! macOS `EngineAllocator` (`#3276`). Kept separate from `allocator_macos.rs`
//! so these tests cannot perturb process-wide `ri_phys_footprint` checks.
#![cfg(target_os = "macos")]

use evb_native_support::allocator::{
    return_freed_buffers, EngineAllocator, MACOS_LARGE_MMAP_THRESHOLD,
};
use std::alloc::{alloc, alloc_zeroed, dealloc, realloc, Layout};
use std::hint::black_box;
use std::slice;
use std::sync::{Arc, Barrier, Once};
use std::thread;

#[global_allocator]
static ALLOCATOR: EngineAllocator = EngineAllocator;

static ENABLE_LARGE_MMAP: Once = Once::new();

fn enable_view_mode() {
    ENABLE_LARGE_MMAP.call_once(return_freed_buffers);
}

fn host_page_size() -> usize {
    // SAFETY: sysconf(_SC_PAGESIZE) is thread-safe and returns the host page size.
    let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    assert!(size > 0 && (size as usize).is_power_of_two());
    size as usize
}

#[inline]
fn pattern(tag: u8, i: usize) -> u8 {
    tag.wrapping_add(((i.wrapping_mul(31)) ^ (i >> 11)) as u8)
}

/// Writes deterministic bytes at a length-independent set of positions (first
/// 4 KiB, first/middle/last byte of every 4 KiB page, and `threshold ± 256`) so
/// shrinking from any `old_len` to any `new_len` preserves every sampled byte
/// in `0..min(old_len, new_len)` while staying fast in unoptimized test builds.
fn fill_samples(buf: &mut [u8], tag: u8) {
    let len = buf.len();
    for (i, slot) in buf[..len.min(4096)].iter_mut().enumerate() {
        *slot = pattern(tag, i);
    }
    for i in (0..len).step_by(4096) {
        buf[i] = pattern(tag, i);
        if i + 2048 < len {
            buf[i + 2048] = pattern(tag, i + 2048);
        }
        if i + 4095 < len {
            buf[i + 4095] = pattern(tag, i + 4095);
        }
    }
    let thresh = MACOS_LARGE_MMAP_THRESHOLD;
    let lo = thresh.saturating_sub(256).min(len);
    let hi = thresh.saturating_add(256).min(len);
    for (offset, slot) in buf[lo..hi].iter_mut().enumerate() {
        *slot = pattern(tag, lo + offset);
    }
    if len > 0 {
        buf[len - 1] = pattern(tag, len - 1);
    }
}

fn check_samples(buf: &[u8], checked_len: usize, tag: u8, ctx: &str) {
    let len = checked_len.min(buf.len());
    for (i, &b) in buf[..len.min(4096)].iter().enumerate() {
        assert_eq!(b, pattern(tag, i), "{ctx}: head mismatch at {i}");
    }
    for i in (0..len).step_by(4096) {
        assert_eq!(buf[i], pattern(tag, i), "{ctx}: page start mismatch at {i}");
        if i + 2048 < len {
            assert_eq!(
                buf[i + 2048],
                pattern(tag, i + 2048),
                "{ctx}: page mid mismatch at {}",
                i + 2048
            );
        }
        if i + 4095 < len {
            assert_eq!(
                buf[i + 4095],
                pattern(tag, i + 4095),
                "{ctx}: page end mismatch at {}",
                i + 4095
            );
        }
    }
    let thresh = MACOS_LARGE_MMAP_THRESHOLD;
    let lo = thresh.saturating_sub(256).min(len);
    let hi = thresh.saturating_add(256).min(len);
    for (offset, &b) in buf[lo..hi].iter().enumerate() {
        assert_eq!(
            b,
            pattern(tag, lo + offset),
            "{ctx}: threshold mismatch at {}",
            lo + offset
        );
    }
}

#[test]
fn large_alloc_zeroed_and_realloc_preserve_contents() {
    enable_view_mode();
    let t = MACOS_LARGE_MMAP_THRESHOLD;
    let above_small = t + (2 << 20);
    let above_mid = t + (4 << 20);
    let above_large = t * 2 + (8 << 20);
    let below_start = t / 2;
    let below_end = t / 4;

    let zeroed = vec![0u8; above_mid];
    assert_eq!(zeroed[0], 0);
    assert_eq!(zeroed[zeroed.len() / 2], 0);
    assert_eq!(zeroed[zeroed.len() - 1], 0);
    drop(black_box(zeroed));

    let tag = 0x5Au8;
    let mut buf = vec![0u8; below_start];
    fill_samples(&mut buf, tag);

    // below_start -> above_mid (System -> mmap)
    buf.reserve_exact(above_mid - below_start);
    check_samples(&buf, below_start, tag, "System->mmap");
    buf.resize(above_mid, 0);
    fill_samples(&mut buf, tag);

    // above_mid -> above_large (mmap -> mmap via mach_vm_copy)
    buf.reserve_exact(above_large - above_mid);
    check_samples(&buf, above_mid, tag, "mmap->mmap");
    buf.resize(above_large, 0);
    fill_samples(&mut buf, tag);

    // above_large -> above_small (mmap tail munmap shrink)
    buf.truncate(above_small);
    buf.shrink_to_fit();
    check_samples(&buf, above_small, tag, "mmap tail shrink");

    // above_small -> below_end (mmap -> System)
    buf.truncate(below_end);
    buf.shrink_to_fit();
    check_samples(&buf, below_end, tag, "mmap->System");
}

#[test]
fn exact_threshold_boundary_grow_shrink_and_same_page_realloc() {
    enable_view_mode();
    let t = MACOS_LARGE_MMAP_THRESHOLD;
    let tag = 0xA3u8;

    // SAFETY: Every pointer comes from `alloc`/`realloc` with the matching layout and is freed once.
    unsafe {
        // Exact boundary: t - 1 (System) -> t (mmap) -> t + 1 (mmap +1 page)
        // -> t + 123 (same rounded page count, in-place) -> t + 1 (same page)
        // -> t (tail munmap of 1 page) -> t - 1 (mmap -> System)
        // -> t + 1 (System -> mmap) -> t - 1 (mmap -> System).
        let mut size = t - 1;
        let mut ptr = alloc(Layout::from_size_align(size, 1).unwrap());
        assert!(!ptr.is_null());
        fill_samples(slice::from_raw_parts_mut(ptr, size), tag);

        let transitions = [
            (t, "t-1 -> t (System->mmap)", false),
            (t + 1, "t -> t+1 (mmap +1 page)", false),
            (t + 123, "t+1 -> t+123 (same rounded page)", true),
            (t + 1, "t+123 -> t+1 (same rounded page shrink)", true),
            (t, "t+1 -> t (tail munmap 1 page)", false),
            (t - 1, "t -> t-1 (mmap->System)", false),
            (t + 1, "t-1 -> t+1 (System->mmap +1 page)", false),
            (t - 1, "t+1 -> t-1 (mmap->System)", false),
        ];

        for (next_size, label, expect_same_ptr) in transitions {
            let old_ptr = ptr;
            let old_layout = Layout::from_size_align(size, 1).unwrap();
            let next_ptr = realloc(ptr, old_layout, next_size);
            assert!(!next_ptr.is_null(), "{label}: realloc returned null");
            if expect_same_ptr {
                assert_eq!(next_ptr, old_ptr, "{label}: expected in-place realloc");
            }
            let preserved = size.min(next_size);
            check_samples(
                slice::from_raw_parts(next_ptr, next_size),
                preserved,
                tag,
                label,
            );
            fill_samples(slice::from_raw_parts_mut(next_ptr, next_size), tag);
            ptr = next_ptr;
            size = next_size;

            // Exercise overflowing new_size (> isize::MAX) in both mmap and System domains.
            if size == t || size == t - 1 {
                let overflow_ptr = realloc(
                    ptr,
                    Layout::from_size_align(size, 1).unwrap(),
                    isize::MAX as usize + 1,
                );
                assert!(
                    overflow_ptr.is_null(),
                    "{label}: overflowing realloc should return null"
                );
                check_samples(
                    slice::from_raw_parts(ptr, size),
                    size,
                    tag,
                    "after overflowing realloc",
                );
            }
        }
        dealloc(ptr, Layout::from_size_align(size, 1).unwrap());

        // alloc_zeroed right around the exact `MACOS_LARGE_MMAP_THRESHOLD` boundary.
        for zero_size in [t - 1, t, t + 1] {
            let layout = Layout::from_size_align(zero_size, 1).unwrap();
            let z = alloc_zeroed(layout);
            assert!(!z.is_null(), "alloc_zeroed({zero_size}) returned null");
            let bytes = slice::from_raw_parts(z, zero_size);
            for i in (0..zero_size).step_by(4096) {
                assert_eq!(bytes[i], 0, "non-zero at {i} for size {zero_size}");
            }
            assert_eq!(bytes[zero_size - 1], 0);
            dealloc(z, layout);
        }
    }
}

#[test]
fn page_and_over_page_alignment_alloc_zeroed_and_realloc_preserve_contents() {
    enable_view_mode();
    let page = host_page_size();
    let t = MACOS_LARGE_MMAP_THRESHOLD;

    // SAFETY: Every pointer is allocated, resized, and deallocated with matching alignment.
    unsafe {
        // `page` exercises the exact `align <= page` mmap boundary; `page * 2` and `page * 4`
        // stay on System (`posix_memalign`) both below and above `MACOS_LARGE_MMAP_THRESHOLD`.
        for (idx, align) in [page, page * 2, page * 4].into_iter().enumerate() {
            let tag = 0x30u8.wrapping_add(idx as u8);

            for &size in &[1 << 20, t, t + (2 << 20)] {
                let layout = Layout::from_size_align(size, align).unwrap();
                let z = alloc_zeroed(layout);
                assert!(
                    !z.is_null(),
                    "alloc_zeroed(size={size}, align={align}) failed"
                );
                assert_eq!(
                    (z as usize) % align,
                    0,
                    "alloc_zeroed misaligned for align={align}"
                );
                let bytes = slice::from_raw_parts(z, size);
                for i in (0..size).step_by(4096) {
                    assert_eq!(bytes[i], 0);
                }
                assert_eq!(bytes[size - 1], 0);
                dealloc(z, layout);
            }

            // Realloc grow and shrink across `MACOS_LARGE_MMAP_THRESHOLD` with align > page.
            let mut size = 4 << 20;
            let mut ptr = alloc(Layout::from_size_align(size, align).unwrap());
            assert!(!ptr.is_null());
            assert_eq!((ptr as usize) % align, 0);
            fill_samples(slice::from_raw_parts_mut(ptr, size), tag);

            for next_size in [t + (2 << 20), t + (10 << 20), t + (1 << 20), 2 << 20] {
                let old_layout = Layout::from_size_align(size, align).unwrap();
                let next_ptr = realloc(ptr, old_layout, next_size);
                assert!(
                    !next_ptr.is_null(),
                    "over-page realloc {size}->{next_size} align={align} returned null"
                );
                assert_eq!(
                    (next_ptr as usize) % align,
                    0,
                    "over-page realloc {size}->{next_size} lost alignment {align}"
                );
                check_samples(
                    slice::from_raw_parts(next_ptr, next_size),
                    size.min(next_size),
                    tag,
                    "over-page realloc",
                );
                fill_samples(slice::from_raw_parts_mut(next_ptr, next_size), tag);
                ptr = next_ptr;
                size = next_size;
            }
            dealloc(ptr, Layout::from_size_align(size, align).unwrap());
        }
    }
}

#[test]
fn concurrent_threads_across_threshold_and_alignments() {
    enable_view_mode();
    let page = host_page_size();
    let t = MACOS_LARGE_MMAP_THRESHOLD;
    let threads = 6usize;
    let barrier = Arc::new(Barrier::new(threads));

    let handles: Vec<_> = (0..threads)
        .map(|tid| {
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                barrier.wait();
                for iter in 0..4usize {
                    let tag = ((tid * 17 + iter * 7 + 1) & 0xff) as u8;
                    // SAFETY: Each thread exclusively owns its own allocations and frees them before exit.
                    unsafe {
                        // 1. Concurrent alloc_zeroed at threshold + 1.
                        let z_layout = Layout::from_size_align(t + 1, 1).unwrap();
                        let z = alloc_zeroed(z_layout);
                        assert!(!z.is_null());
                        let z_bytes = slice::from_raw_parts(z, t + 1);
                        assert_eq!(z_bytes[0], 0);
                        assert_eq!(z_bytes[t], 0);
                        dealloc(z, z_layout);

                        // 2. Concurrent System -> mmap -> mach_vm_copy -> tail munmap -> System.
                        let mut size = t - 1;
                        let mut ptr = alloc(Layout::from_size_align(size, 16).unwrap());
                        assert!(!ptr.is_null());
                        fill_samples(slice::from_raw_parts_mut(ptr, size), tag);
                        for next_size in [t, t + (4 << 20), t + 64, t - 1] {
                            let next_ptr =
                                realloc(ptr, Layout::from_size_align(size, 16).unwrap(), next_size);
                            assert!(!next_ptr.is_null());
                            check_samples(
                                slice::from_raw_parts(next_ptr, next_size),
                                size.min(next_size),
                                tag,
                                "concurrent boundary realloc",
                            );
                            fill_samples(slice::from_raw_parts_mut(next_ptr, next_size), tag);
                            ptr = next_ptr;
                            size = next_size;
                        }
                        dealloc(ptr, Layout::from_size_align(size, 16).unwrap());

                        // 3. Concurrent over-page alignment across threshold.
                        let align = page * 2;
                        let mut a_size = t + (1 << 20);
                        let mut a_ptr = alloc(Layout::from_size_align(a_size, align).unwrap());
                        assert!(!a_ptr.is_null());
                        assert_eq!((a_ptr as usize) % align, 0);
                        fill_samples(slice::from_raw_parts_mut(a_ptr, a_size), tag ^ 0x55);
                        let grown = t + (5 << 20);
                        a_ptr = realloc(
                            a_ptr,
                            Layout::from_size_align(a_size, align).unwrap(),
                            grown,
                        );
                        assert!(!a_ptr.is_null());
                        assert_eq!((a_ptr as usize) % align, 0);
                        check_samples(
                            slice::from_raw_parts(a_ptr, grown),
                            a_size,
                            tag ^ 0x55,
                            "concurrent over-page grow",
                        );
                        a_size = grown;
                        let shrunk = 2 << 20;
                        a_ptr = realloc(
                            a_ptr,
                            Layout::from_size_align(a_size, align).unwrap(),
                            shrunk,
                        );
                        assert!(!a_ptr.is_null());
                        assert_eq!((a_ptr as usize) % align, 0);
                        check_samples(
                            slice::from_raw_parts(a_ptr, shrunk),
                            shrunk,
                            tag ^ 0x55,
                            "concurrent over-page shrink",
                        );
                        dealloc(a_ptr, Layout::from_size_align(shrunk, align).unwrap());
                    }
                }
            })
        })
        .collect();

    for handle in handles {
        handle.join().expect("allocator worker thread panicked");
    }
}
