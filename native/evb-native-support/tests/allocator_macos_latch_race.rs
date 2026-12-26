//! Verifies macOS `EngineAllocator` when allocations exist BEFORE the latch is
//! set and multiple threads race `return_freed_buffers()` against large
//! `alloc`/`alloc_zeroed`/`realloc`/`dealloc` operations DURING the latch.
//!
//! Kept in its own integration test file because the latch is process-wide.
#![cfg(target_os = "macos")]

use evb_native_support::allocator::{
    return_freed_buffers, EngineAllocator, MACOS_LARGE_MMAP_THRESHOLD,
};
use std::alloc::{alloc, alloc_zeroed, dealloc, realloc, Layout};
use std::slice;
use std::sync::{Arc, Barrier};
use std::thread;

#[global_allocator]
static ALLOCATOR: EngineAllocator = EngineAllocator;

extern "C" {
    fn malloc_size(ptr: *const libc::c_void) -> libc::size_t;
}

fn is_mmap_ptr(ptr: *const u8) -> bool {
    // SAFETY: `malloc_size` returns 0 for direct anonymous `mmap` mappings and
    // > 0 for pointers owned by `libmalloc` (`System`).
    unsafe { malloc_size(ptr.cast()) == 0 }
}

fn host_page_size() -> usize {
    // SAFETY: sysconf(_SC_PAGESIZE) is thread-safe.
    let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    assert!(size > 0 && (size as usize).is_power_of_two());
    size as usize
}

#[inline]
fn pattern(tag: u8, i: usize) -> u8 {
    tag.wrapping_add(((i.wrapping_mul(31)) ^ (i >> 11)) as u8)
}

fn fill_samples(buf: &mut [u8], tag: u8) {
    let len = buf.len();
    for i in (0..len).step_by(4096) {
        buf[i] = pattern(tag, i);
    }
    let t = MACOS_LARGE_MMAP_THRESHOLD;
    for i in [t - 1, t, t + 1] {
        if i < len {
            buf[i] = pattern(tag, i);
        }
    }
    if len > 0 {
        buf[len - 1] = pattern(tag, len - 1);
    }
}

fn check_samples(buf: &[u8], checked_len: usize, tag: u8, ctx: &str) {
    let len = checked_len.min(buf.len());
    for i in (0..len).step_by(4096) {
        assert_eq!(buf[i], pattern(tag, i), "{ctx}: mismatch at {i}");
    }
    let t = MACOS_LARGE_MMAP_THRESHOLD;
    for i in [t - 1, t, t + 1] {
        if i < len {
            assert_eq!(buf[i], pattern(tag, i), "{ctx}: boundary mismatch at {i}");
        }
    }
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

#[test]
fn pre_latch_blocks_and_concurrent_latch_race_never_mix_allocators() {
    let page = host_page_size();
    let t = MACOS_LARGE_MMAP_THRESHOLD;

    // Phase 1: Allocate live sub-threshold blocks BEFORE the latch is set.
    // None of these touch >= 8 MiB, so MMAP_STATE remains UNLATCHED.
    struct PreBlock {
        ptr: *mut u8,
        size: usize,
        align: usize,
        tag: u8,
    }
    let pre_specs = [
        (4096usize, 1usize, false),
        (1 << 20, 16, true),
        (t - 1, 1, false),
        (t - 1, 16, true),
        (t - page, page, false),
        (t - 1, page, true),
        (4 << 20, page * 2, false),
        (t - 1, page * 2, true),
    ];
    let mut pre_blocks = Vec::with_capacity(pre_specs.len());

    // SAFETY: Each `PreBlock` is exclusively owned by this test until Phase 3.
    unsafe {
        for (idx, &(size, align, zeroed)) in pre_specs.iter().enumerate() {
            let layout = Layout::from_size_align(size, align).unwrap();
            let ptr = if zeroed {
                alloc_zeroed(layout)
            } else {
                alloc(layout)
            };
            assert!(!ptr.is_null());
            assert_eq!((ptr as usize) % align, 0);
            assert!(!is_mmap_ptr(ptr), "sub-threshold pre-block must use System");
            let buf = slice::from_raw_parts_mut(ptr, size);
            if zeroed {
                for i in (0..size).step_by(4096) {
                    assert_eq!(buf[i], 0);
                }
                assert_eq!(buf[size - 1], 0);
            }
            let tag = 0x10u8.wrapping_add(idx as u8);
            fill_samples(buf, tag);
            pre_blocks.push(PreBlock {
                ptr,
                size,
                align,
                tag,
            });
        }
    }

    // Phase 2: Race `return_freed_buffers()` against 5 worker threads performing
    // random alloc / alloc_zeroed / realloc / dealloc across the 8 MiB threshold.
    // Regardless of which thread wins the one-way latch, EVERY thread must agree
    // on one consistent allocator domain for >= 8 MiB (align <= page) blocks.
    let total_threads = 6usize;
    let barrier = Arc::new(Barrier::new(total_threads));

    let latch_barrier = Arc::clone(&barrier);
    let latch_handle = thread::spawn(move || {
        latch_barrier.wait();
        return_freed_buffers();
    });

    let worker_handles: Vec<_> = (0..(total_threads - 1))
        .map(|tid| {
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                let sizes = [1 << 20, t - 1, t, t + 1, t + page, t + (2 << 20)];
                let aligns = [1usize, 16, page, page * 2];
                struct Slot {
                    ptr: *mut u8,
                    size: usize,
                    align: usize,
                    tag: u8,
                }
                let mut rng = XorShift64(0x1234_5678_9ABC_DEF0 ^ ((tid as u64 + 1) * 0x9E37_79B9));
                let mut slots: Vec<Slot> = Vec::new();
                let mut observed_domain: Option<bool> = None;

                // Pre-seed one sub-threshold slot on each worker before the barrier so
                // threads also race `< 8 MiB -> >= 8 MiB` realloc against the latch.
                // SAFETY: Each worker exclusively owns its own slots.
                unsafe {
                    let seed_size = t - 1;
                    let seed_layout = Layout::from_size_align(seed_size, 16).unwrap();
                    let seed_ptr = alloc(seed_layout);
                    assert!(!seed_ptr.is_null());
                    let seed_tag = ((tid + 1) * 11) as u8;
                    fill_samples(slice::from_raw_parts_mut(seed_ptr, seed_size), seed_tag);
                    slots.push(Slot {
                        ptr: seed_ptr,
                        size: seed_size,
                        align: 16,
                        tag: seed_tag,
                    });

                    barrier.wait();

                    for step in 0..48usize {
                        let op = if step == 0 {
                            match tid % 3 {
                                0 => 0, // force immediate >= 8 MiB alloc
                                1 => 1, // force immediate >= 8 MiB alloc_zeroed
                                _ => 4, // force immediate < 8 MiB -> >= 8 MiB realloc
                            }
                        } else {
                            rng.next_usize(10)
                        };
                        if slots.is_empty() || (slots.len() < 4 && op < 4) {
                            let sz = if step == 0 {
                                t + (tid % 2)
                            } else {
                                sizes[rng.next_usize(sizes.len())]
                            };
                            let al = if step == 0 {
                                16
                            } else {
                                aligns[rng.next_usize(aligns.len())]
                            };
                            let l = Layout::from_size_align(sz, al).unwrap();
                            let zeroed = (op & 1) == 1;
                            let p = if zeroed { alloc_zeroed(l) } else { alloc(l) };
                            assert!(!p.is_null());
                            assert_eq!((p as usize) % al, 0);
                            if sz >= t && al <= page {
                                let domain = is_mmap_ptr(p);
                                if let Some(prev) = observed_domain {
                                    assert_eq!(domain, prev, "domain flipped mid-process");
                                } else {
                                    observed_domain = Some(domain);
                                }
                            } else {
                                assert!(!is_mmap_ptr(p));
                            }
                            let buf = slice::from_raw_parts_mut(p, sz);
                            if zeroed {
                                assert_eq!(buf[0], 0);
                                assert_eq!(buf[sz - 1], 0);
                            }
                            let tag = ((tid * 37 + step * 13 + 5) & 0xff) as u8;
                            fill_samples(buf, tag);
                            slots.push(Slot {
                                ptr: p,
                                size: sz,
                                align: al,
                                tag,
                            });
                        } else if op < 8 {
                            let idx = rng.next_usize(slots.len());
                            let slot = &mut slots[idx];
                            check_samples(
                                slice::from_raw_parts(slot.ptr, slot.size),
                                slot.size,
                                slot.tag,
                                "race before realloc",
                            );
                            let next_sz = if step == 0 {
                                t + (1 << 20)
                            } else {
                                sizes[rng.next_usize(sizes.len())]
                            };
                            let old_l = Layout::from_size_align(slot.size, slot.align).unwrap();
                            let np = realloc(slot.ptr, old_l, next_sz);
                            assert!(!np.is_null());
                            assert_eq!((np as usize) % slot.align, 0);
                            if next_sz >= t && slot.align <= page {
                                let domain = is_mmap_ptr(np);
                                if let Some(prev) = observed_domain {
                                    assert_eq!(domain, prev, "domain flipped on realloc");
                                } else {
                                    observed_domain = Some(domain);
                                }
                            } else {
                                assert!(!is_mmap_ptr(np));
                            }
                            check_samples(
                                slice::from_raw_parts(np, next_sz),
                                slot.size.min(next_sz),
                                slot.tag,
                                "race after realloc",
                            );
                            let next_tag = slot.tag.wrapping_add(17);
                            fill_samples(slice::from_raw_parts_mut(np, next_sz), next_tag);
                            slot.ptr = np;
                            slot.size = next_sz;
                            slot.tag = next_tag;
                        } else {
                            let idx = rng.next_usize(slots.len());
                            let slot = slots.swap_remove(idx);
                            check_samples(
                                slice::from_raw_parts(slot.ptr, slot.size),
                                slot.size,
                                slot.tag,
                                "race before dealloc",
                            );
                            dealloc(
                                slot.ptr,
                                Layout::from_size_align(slot.size, slot.align).unwrap(),
                            );
                        }
                    }

                    for slot in slots {
                        check_samples(
                            slice::from_raw_parts(slot.ptr, slot.size),
                            slot.size,
                            slot.tag,
                            "race cleanup",
                        );
                        dealloc(
                            slot.ptr,
                            Layout::from_size_align(slot.size, slot.align).unwrap(),
                        );
                    }
                }
                observed_domain.expect("worker must have observed at least one >= 8 MiB block")
            })
        })
        .collect();

    latch_handle.join().expect("latch thread panicked");
    let domains: Vec<bool> = worker_handles
        .into_iter()
        .map(|h| h.join().expect("worker thread panicked"))
        .collect();
    let winning_domain = domains[0];
    assert!(
        domains.iter().all(|&d| d == winning_domain),
        "threads disagreed on allocator domain during latch race: {domains:?}"
    );

    // Phase 3: Every sub-threshold block allocated BEFORE the latch must cleanly
    // deallocate or grow across 8 MiB and shrink back under the winning domain.
    // SAFETY: Each `PreBlock` is still valid and exclusively owned here.
    unsafe {
        for (idx, block) in pre_blocks.into_iter().enumerate() {
            check_samples(
                slice::from_raw_parts(block.ptr, block.size),
                block.size,
                block.tag,
                "pre-block after latch",
            );
            if idx.is_multiple_of(2) {
                // Free directly after latch.
                assert!(!is_mmap_ptr(block.ptr));
                dealloc(
                    block.ptr,
                    Layout::from_size_align(block.size, block.align).unwrap(),
                );
            } else {
                // Grow pre-latch block across 8 MiB, verify winning domain, shrink back, free.
                let grown = t + (2 << 20);
                let p1 = realloc(
                    block.ptr,
                    Layout::from_size_align(block.size, block.align).unwrap(),
                    grown,
                );
                assert!(!p1.is_null());
                assert_eq!((p1 as usize) % block.align, 0);
                let expect_mmap = winning_domain && block.align <= page;
                assert_eq!(is_mmap_ptr(p1), expect_mmap);
                check_samples(
                    slice::from_raw_parts(p1, grown),
                    block.size,
                    block.tag,
                    "pre-block grown across 8 MiB",
                );
                fill_samples(slice::from_raw_parts_mut(p1, grown), block.tag ^ 0x33);

                let shrunk = t - 1;
                let p2 = realloc(
                    p1,
                    Layout::from_size_align(grown, block.align).unwrap(),
                    shrunk,
                );
                assert!(!p2.is_null());
                assert_eq!((p2 as usize) % block.align, 0);
                assert!(!is_mmap_ptr(p2));
                check_samples(
                    slice::from_raw_parts(p2, shrunk),
                    shrunk,
                    block.tag ^ 0x33,
                    "pre-block shrunk below 8 MiB",
                );
                dealloc(p2, Layout::from_size_align(shrunk, block.align).unwrap());
            }
        }
    }
}
