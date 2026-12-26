//! Functional, boundary, over-page alignment, and concurrency tests for
//! macOS `EngineAllocator` (`#3276`). Kept separate from `allocator_macos.rs`
//! so these tests cannot perturb process-wide `ri_phys_footprint` checks.
#![cfg(target_os = "macos")]

use evb_native_support::allocator::{
    return_freed_buffers, EngineAllocator, MACOS_LARGE_MMAP_THRESHOLD,
};
use std::alloc::{alloc, alloc_zeroed, dealloc, realloc, Layout};
use std::hint::black_box;
use std::sync::{Arc, Barrier, Once};
use std::thread;

#[global_allocator]
static ALLOCATOR: EngineAllocator = EngineAllocator;

extern "C" {
    static mach_task_self_: libc::c_uint;
    fn mach_vm_allocate(
        target: libc::c_uint,
        address: *mut u64,
        size: u64,
        flags: libc::c_int,
    ) -> libc::c_int;
    fn malloc_size(ptr: *const libc::c_void) -> libc::size_t;
}

fn is_system_ptr(ptr: *const u8) -> bool {
    // SAFETY: `malloc_size` returns > 0 for pointers owned by Apple's `libmalloc`
    // zones (`System`) and 0 for direct anonymous `mmap` mappings.
    unsafe { malloc_size(ptr.cast()) > 0 }
}

fn assert_domain(ptr: *const u8, size: usize, align: usize, page: usize, ctx: &str) {
    let expect_mmap = size >= MACOS_LARGE_MMAP_THRESHOLD && align <= page;
    let is_sys = is_system_ptr(ptr);
    assert_eq!(
        !is_sys, expect_mmap,
        "{ctx}: allocator domain mismatch for size={size} align={align} page={page} (is_system={is_sys})"
    );
}

struct XorShift64(u64);

impl XorShift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_usize(&mut self, upper: usize) -> usize {
        (self.next_u64() as usize) % upper
    }
}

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

/// Writes deterministic bytes via raw pointers at a length-independent set of
/// positions (first 4 KiB, first/middle/last byte of every 4 KiB page, and
/// `threshold ± 256`) without constructing `&mut [u8]` over uninitialized
/// allocator memory.
unsafe fn fill_samples_raw(ptr: *mut u8, len: usize, tag: u8) {
    for i in 0..len.min(4096) {
        ptr.add(i).write(pattern(tag, i));
    }
    for i in (0..len).step_by(4096) {
        ptr.add(i).write(pattern(tag, i));
        if i + 2048 < len {
            ptr.add(i + 2048).write(pattern(tag, i + 2048));
        }
        if i + 4095 < len {
            ptr.add(i + 4095).write(pattern(tag, i + 4095));
        }
    }
    let thresh = MACOS_LARGE_MMAP_THRESHOLD;
    let lo = thresh.saturating_sub(256).min(len);
    let hi = thresh.saturating_add(256).min(len);
    for i in lo..hi {
        ptr.add(i).write(pattern(tag, i));
    }
    if len > 0 {
        ptr.add(len - 1).write(pattern(tag, len - 1));
    }
}

/// Reads only indices previously written by [`fill_samples_raw`] within `0..checked_len`.
unsafe fn check_samples_raw(ptr: *const u8, checked_len: usize, tag: u8, ctx: &str) {
    for i in 0..checked_len.min(4096) {
        assert_eq!(
            ptr.add(i).read(),
            pattern(tag, i),
            "{ctx}: head mismatch at {i}"
        );
    }
    for i in (0..checked_len).step_by(4096) {
        assert_eq!(
            ptr.add(i).read(),
            pattern(tag, i),
            "{ctx}: page start mismatch at {i}"
        );
        if i + 2048 < checked_len {
            assert_eq!(
                ptr.add(i + 2048).read(),
                pattern(tag, i + 2048),
                "{ctx}: page mid mismatch at {}",
                i + 2048
            );
        }
        if i + 4095 < checked_len {
            assert_eq!(
                ptr.add(i + 4095).read(),
                pattern(tag, i + 4095),
                "{ctx}: page end mismatch at {}",
                i + 4095
            );
        }
    }
    let thresh = MACOS_LARGE_MMAP_THRESHOLD;
    let lo = thresh.saturating_sub(256).min(checked_len);
    let hi = thresh.saturating_add(256).min(checked_len);
    for i in lo..hi {
        assert_eq!(
            ptr.add(i).read(),
            pattern(tag, i),
            "{ctx}: threshold mismatch at {i}"
        );
    }
}

fn fill_samples(buf: &mut [u8], tag: u8) {
    // SAFETY: `buf` is a valid, exclusively owned slice of `buf.len()` bytes.
    unsafe { fill_samples_raw(buf.as_mut_ptr(), buf.len(), tag) };
}

fn check_samples(buf: &[u8], checked_len: usize, tag: u8, ctx: &str) {
    // SAFETY: `checked_len.min(buf.len())` stays within `buf`.
    unsafe { check_samples_raw(buf.as_ptr(), checked_len.min(buf.len()), tag, ctx) };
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
        fill_samples_raw(ptr, size, tag);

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
            check_samples_raw(next_ptr, preserved, tag, label);
            fill_samples_raw(next_ptr, next_size, tag);
            ptr = next_ptr;
            size = next_size;

            // Exercise valid near-isize::MAX sizes (which round to isize::MAX + 1
            // in `mmap_len` on both 4 KiB and 16 KiB pages) in both mmap and System domains.
            if size == t || size == t - 1 {
                let page = host_page_size();
                for huge in [
                    isize::MAX as usize - (page - 1),
                    isize::MAX as usize - (page - 2),
                    isize::MAX as usize,
                ] {
                    let overflow_ptr = black_box(realloc(
                        ptr,
                        Layout::from_size_align(size, 1).unwrap(),
                        black_box(huge),
                    ));
                    assert!(
                        overflow_ptr.is_null(),
                        "{label}: huge realloc ({huge}) should return null"
                    );
                }
                check_samples_raw(ptr, size, tag, "after huge realloc");
            }
        }
        dealloc(ptr, Layout::from_size_align(size, 1).unwrap());

        // Valid alloc / alloc_zeroed near isize::MAX must return null cleanly.
        // `black_box` prevents LLVM from eliding dead `#[rustc_allocator]` calls
        // and folding `.is_null()` to `false` under optimized profiles.
        let page = host_page_size();
        for (sz, align) in [
            (isize::MAX as usize, 1usize),
            (isize::MAX as usize - (page - 2), 1),
            (isize::MAX as usize - (page - 1), page),
        ] {
            let layout = black_box(Layout::from_size_align(sz, align).unwrap());
            let p = black_box(alloc(layout));
            assert!(p.is_null(), "alloc({sz}, {align}) must be null");
            let z = black_box(alloc_zeroed(layout));
            assert!(z.is_null(), "alloc_zeroed({sz}, {align}) must be null");
        }

        // alloc_zeroed right around the exact `MACOS_LARGE_MMAP_THRESHOLD` boundary.
        for zero_size in [t - 1, t, t + 1] {
            let layout = Layout::from_size_align(zero_size, 1).unwrap();
            let z = alloc_zeroed(layout);
            assert!(!z.is_null(), "alloc_zeroed({zero_size}) returned null");
            for i in (0..zero_size).step_by(4096) {
                assert_eq!(z.add(i).read(), 0, "non-zero at {i} for size {zero_size}");
            }
            assert_eq!(z.add(zero_size - 1).read(), 0);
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
                for i in (0..size).step_by(4096) {
                    assert_eq!(z.add(i).read(), 0);
                }
                assert_eq!(z.add(size - 1).read(), 0);
                dealloc(z, layout);
            }

            // Realloc grow and shrink across `MACOS_LARGE_MMAP_THRESHOLD` with align > page.
            let mut size = 4 << 20;
            let mut ptr = alloc(Layout::from_size_align(size, align).unwrap());
            assert!(!ptr.is_null());
            assert_eq!((ptr as usize) % align, 0);
            fill_samples_raw(ptr, size, tag);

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
                check_samples_raw(next_ptr, size.min(next_size), tag, "over-page realloc");
                fill_samples_raw(next_ptr, next_size, tag);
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
                        assert_eq!(z.read(), 0);
                        assert_eq!(z.add(t).read(), 0);
                        dealloc(z, z_layout);

                        // 2. Concurrent System -> mmap -> mach_vm_copy -> tail munmap -> System.
                        let mut size = t - 1;
                        let mut ptr = alloc(Layout::from_size_align(size, 16).unwrap());
                        assert!(!ptr.is_null());
                        fill_samples_raw(ptr, size, tag);
                        for next_size in [t, t + (4 << 20), t + 64, t - 1] {
                            let next_ptr =
                                realloc(ptr, Layout::from_size_align(size, 16).unwrap(), next_size);
                            assert!(!next_ptr.is_null());
                            check_samples_raw(
                                next_ptr,
                                size.min(next_size),
                                tag,
                                "concurrent boundary realloc",
                            );
                            fill_samples_raw(next_ptr, next_size, tag);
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
                        fill_samples_raw(a_ptr, a_size, tag ^ 0x55);
                        let grown = t + (5 << 20);
                        a_ptr = realloc(
                            a_ptr,
                            Layout::from_size_align(a_size, align).unwrap(),
                            grown,
                        );
                        assert!(!a_ptr.is_null());
                        assert_eq!((a_ptr as usize) % align, 0);
                        check_samples_raw(a_ptr, a_size, tag ^ 0x55, "concurrent over-page grow");
                        a_size = grown;
                        let shrunk = 2 << 20;
                        a_ptr = realloc(
                            a_ptr,
                            Layout::from_size_align(a_size, align).unwrap(),
                            shrunk,
                        );
                        assert!(!a_ptr.is_null());
                        assert_eq!((a_ptr as usize) % align, 0);
                        check_samples_raw(a_ptr, shrunk, tag ^ 0x55, "concurrent over-page shrink");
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

#[test]
fn small_step_growth_and_occupied_tail_fallback() {
    enable_view_mode();
    let page = host_page_size();
    let t = MACOS_LARGE_MMAP_THRESHOLD;

    // 1. Small-step Vec growth above 8 MiB preserves contents across in-place
    //    `mach_vm_allocate` extensions and subsequent tail `munmap` shrink.
    let mut v: Vec<u8> = Vec::with_capacity(t);
    v.resize(t, 0x3A);
    assert_domain(v.as_ptr(), v.capacity(), 1, page, "small-step start");
    let step = 64usize << 10;
    let steps = 256usize; // 8 MiB -> 24 MiB in 256 steps
    for step_idx in 0..steps {
        v.reserve_exact(step);
        let start = v.len();
        v.resize(start + step, ((step_idx + 1) & 0xff) as u8);
    }
    assert_domain(v.as_ptr(), v.capacity(), 1, page, "small-step end");
    assert_eq!(v[0], 0x3A);
    assert_eq!(v[t - 1], 0x3A);
    for step_idx in 0..steps {
        let base = t + step_idx * step;
        let expected = ((step_idx + 1) & 0xff) as u8;
        assert_eq!(v[base], expected, "step {step_idx} start mismatch");
        assert_eq!(v[base + step - 1], expected, "step {step_idx} end mismatch");
    }
    // Tail shrink after in-place extensions must remain valid and preserve data.
    v.truncate(t + step);
    v.shrink_to_fit();
    assert_eq!(v[0], 0x3A);
    assert_eq!(v[t + step - 1], 1);
    drop(v);

    // 2. Deterministically occupy the exact tail page right after an 8 MiB
    //    mapping so `realloc` must fail `VM_FLAGS_FIXED`, leave the neighbor
    //    page untouched, and fall back to `mmap` + `mach_vm_copy`.
    // SAFETY: Every pointer and blocker mapping is owned exclusively here and
    // unmapped/deallocated with matching size before returning.
    unsafe {
        let old_layout = Layout::from_size_align(t, 16).unwrap();
        let mut held = Vec::new();
        let mut pinned = None;
        for _ in 0..16 {
            let p = alloc(old_layout);
            assert!(!p.is_null());
            assert_domain(p, t, 16, page, "occupied-tail start");
            let mut tail_addr = p.add(t) as usize as u64;
            if mach_vm_allocate(mach_task_self_, &mut tail_addr, page as u64, 0) == 0 {
                assert_eq!(tail_addr, p.add(t) as usize as u64);
                pinned = Some((p, tail_addr as usize as *mut u8));
                break;
            }
            held.push(p);
        }
        for p in held {
            dealloc(p, old_layout);
        }
        let (p, blocker) = pinned.expect("failed to map sentinel blocker at tail address");
        blocker.write(0xEE);
        blocker.add(page - 1).write(0x77);
        fill_samples_raw(p, t, 0x6B);

        let grown = t + (2 << 20);
        let next_ptr = realloc(p, old_layout, grown);
        assert!(!next_ptr.is_null(), "occupied-tail realloc returned null");
        assert_ne!(
            next_ptr, p,
            "occupied-tail realloc must relocate instead of extending in place"
        );
        assert_domain(next_ptr, grown, 16, page, "occupied-tail grown");
        assert_eq!(blocker.read(), 0xEE, "neighbor tail start was clobbered");
        assert_eq!(
            blocker.add(page - 1).read(),
            0x77,
            "neighbor tail end was clobbered"
        );
        check_samples_raw(next_ptr, t, 0x6B, "occupied-tail fallback");

        dealloc(next_ptr, Layout::from_size_align(grown, 16).unwrap());
        assert_eq!(libc::munmap(blocker.cast(), page), 0);
    }
}

#[test]
fn many_large_mappings_allocate_and_release_cleanly() {
    enable_view_mode();
    let page = host_page_size();
    let t = MACOS_LARGE_MMAP_THRESHOLD;
    let layout = Layout::from_size_align(t, 16).unwrap();

    // 512 simultaneous 8 MiB mappings (4 GiB VA, ~16 MiB touched RAM).
    // SAFETY: Every pointer is owned exclusively here and freed with the same layout.
    unsafe {
        let mut ptrs = Vec::with_capacity(512);
        for i in 0..512usize {
            let p = alloc(layout);
            assert!(!p.is_null(), "mapping {i} returned null");
            assert_domain(p, t, 16, page, "many mappings");
            *p = (i & 0xff) as u8;
            *p.add(t - 1) = ((i >> 1) ^ 0x5A) as u8;
            ptrs.push(p);
        }
        for (i, &p) in ptrs.iter().enumerate() {
            assert_eq!(*p, (i & 0xff) as u8);
            assert_eq!(*p.add(t - 1), ((i >> 1) ^ 0x5A) as u8);
            dealloc(p, layout);
        }
    }
}

#[test]
fn random_operations_match_model_after_latch() {
    enable_view_mode();
    let page = host_page_size();
    let t = MACOS_LARGE_MMAP_THRESHOLD;
    let aligns = [1usize, 8, 16, 64, 4096, page / 2, page, page * 2, page * 4];
    let sizes = [
        1usize,
        17,
        4096,
        1 << 20,
        t - page,
        t - 4096,
        t - 1,
        t,
        t + 1,
        t + 123,
        t + 4095,
        t + 4096,
        t + 4097,
        t + page - 1,
        t + page,
        t + page + 1,
        t + (1 << 20),
        t + (4 << 20),
        t * 2 + 77,
    ];

    struct Slot {
        ptr: *mut u8,
        size: usize,
        align: usize,
        tag: u8,
    }

    let mut rng = XorShift64(0x5EED_CAFE_1020_3040);
    let mut slots: Vec<Slot> = Vec::new();

    // SAFETY: Each live `Slot` tracks the exact pointer and layout currently held.
    unsafe {
        for step in 0..320usize {
            let op = rng.next_usize(10);
            if slots.is_empty() || (slots.len() < 12 && op < 4) {
                let size = sizes[rng.next_usize(sizes.len())];
                let align = aligns[rng.next_usize(aligns.len())];
                let layout = Layout::from_size_align(size, align).unwrap();
                let zeroed = (op & 1) == 1;
                let ptr = if zeroed {
                    alloc_zeroed(layout)
                } else {
                    alloc(layout)
                };
                assert!(!ptr.is_null(), "step {step}: alloc failed");
                assert_eq!((ptr as usize) % align, 0, "step {step}: misaligned");
                assert_domain(ptr, size, align, page, "model alloc");
                if zeroed {
                    for i in (0..size).step_by(4096) {
                        assert_eq!(ptr.add(i).read(), 0, "step {step}: non-zero at {i}");
                    }
                    assert_eq!(ptr.add(size - 1).read(), 0, "step {step}: non-zero tail");
                }
                let tag = ((step * 29 + 7) & 0xff) as u8;
                fill_samples_raw(ptr, size, tag);
                slots.push(Slot {
                    ptr,
                    size,
                    align,
                    tag,
                });
            } else if op < 8 {
                let idx = rng.next_usize(slots.len());
                let slot = &mut slots[idx];
                check_samples_raw(slot.ptr, slot.size, slot.tag, "before model realloc");
                let new_size = sizes[rng.next_usize(sizes.len())];
                let old_layout = Layout::from_size_align(slot.size, slot.align).unwrap();
                let old_mmap = slot.size >= t && slot.align <= page;
                let new_mmap = new_size >= t && slot.align <= page;
                let old_rounded = (slot.size + (page - 1)) & !(page - 1);
                let new_rounded = (new_size + (page - 1)) & !(page - 1);
                let next_ptr = realloc(slot.ptr, old_layout, new_size);
                assert!(!next_ptr.is_null(), "step {step}: realloc failed");
                assert_eq!(
                    (next_ptr as usize) % slot.align,
                    0,
                    "step {step}: realloc misaligned"
                );
                assert_domain(next_ptr, new_size, slot.align, page, "model realloc");
                if old_mmap && new_mmap && old_rounded == new_rounded {
                    assert_eq!(next_ptr, slot.ptr, "step {step}: same-page realloc moved");
                }
                let preserved = slot.size.min(new_size);
                check_samples_raw(next_ptr, preserved, slot.tag, "after model realloc");
                let next_tag = slot.tag.wrapping_add(13).wrapping_add((step & 0xff) as u8);
                fill_samples_raw(next_ptr, new_size, next_tag);
                slot.ptr = next_ptr;
                slot.size = new_size;
                slot.tag = next_tag;
            } else {
                let idx = rng.next_usize(slots.len());
                let slot = slots.swap_remove(idx);
                check_samples_raw(slot.ptr, slot.size, slot.tag, "before model dealloc");
                assert_domain(slot.ptr, slot.size, slot.align, page, "model dealloc");
                dealloc(
                    slot.ptr,
                    Layout::from_size_align(slot.size, slot.align).unwrap(),
                );
            }
        }

        for slot in slots {
            check_samples_raw(slot.ptr, slot.size, slot.tag, "final model cleanup");
            assert_domain(slot.ptr, slot.size, slot.align, page, "final cleanup");
            dealloc(
                slot.ptr,
                Layout::from_size_align(slot.size, slot.align).unwrap(),
            );
        }
    }
}
