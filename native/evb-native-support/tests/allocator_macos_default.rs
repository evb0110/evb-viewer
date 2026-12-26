//! Verifies the default (batch/`evb-engine run`) macOS `EngineAllocator` path
//! when `return_freed_buffers()` is NOT called before the first `>= 8 MiB`
//! allocation, and verifies that a late `return_freed_buffers()` call after a
//! large allocation is a safe no-op that never mixes `System` and `munmap`.
//!
//! Kept in its own integration test file because the allocator latch is
//! process-wide.
#![cfg(target_os = "macos")]

use evb_native_support::allocator::{
    return_freed_buffers, EngineAllocator, MACOS_LARGE_MMAP_THRESHOLD,
};
use std::alloc::{alloc, alloc_zeroed, dealloc, realloc, Layout};
use std::slice;

#[global_allocator]
static ALLOCATOR: EngineAllocator = EngineAllocator;

extern "C" {
    fn malloc_size(ptr: *const libc::c_void) -> libc::size_t;
}

fn assert_system_owned(ptr: *const u8, size: usize, ctx: &str) {
    // SAFETY: `malloc_size` returns >= requested size for `System` (`libmalloc`) pointers.
    let owned = unsafe { malloc_size(ptr.cast()) };
    assert!(
        owned >= size,
        "{ctx}: expected System pointer (malloc_size >= {size}), got {owned}"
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

fn byte_at(tag: u8, i: usize) -> u8 {
    tag.wrapping_add(((i.wrapping_mul(31)) ^ (i >> 11)) as u8)
}

fn fill_edges(buf: &mut [u8], tag: u8) {
    let len = buf.len();
    for i in (0..len).step_by(4096) {
        buf[i] = byte_at(tag, i);
    }
    let t = MACOS_LARGE_MMAP_THRESHOLD;
    for i in [t - 1, t, t + 1] {
        if i < len {
            buf[i] = byte_at(tag, i);
        }
    }
    if len > 0 {
        buf[len - 1] = byte_at(tag, len - 1);
    }
}

fn check_edges(buf: &[u8], checked_len: usize, tag: u8) {
    let len = checked_len.min(buf.len());
    for i in (0..len).step_by(4096) {
        assert_eq!(buf[i], byte_at(tag, i), "mismatch at {i}");
    }
    let t = MACOS_LARGE_MMAP_THRESHOLD;
    for i in [t - 1, t, t + 1] {
        if i < len {
            assert_eq!(buf[i], byte_at(tag, i), "boundary mismatch at {i}");
        }
    }
}

#[test]
fn default_mode_stays_on_system_and_late_enable_is_safe_noop() {
    let t = MACOS_LARGE_MMAP_THRESHOLD;

    // SAFETY: Every pointer is allocated, resized, and deallocated with matching layouts.
    unsafe {
        // First >= 8 MiB allocation latches default System mode.
        let mut size = t + (4 << 20);
        let mut ptr = alloc_zeroed(Layout::from_size_align(size, 1).unwrap());
        assert!(!ptr.is_null());
        assert_system_owned(ptr, size, "initial large alloc_zeroed");
        assert_eq!(*ptr, 0);
        assert_eq!(*ptr.add(size - 1), 0);
        fill_edges(slice::from_raw_parts_mut(ptr, size), 0x42);

        // Calling return_freed_buffers() AFTER a >= 8 MiB allocation must be a
        // safe no-op; otherwise realloc/dealloc of `ptr` would pass a System
        // pointer to `munmap`.
        return_freed_buffers();

        for next_size in [t + (8 << 20), t, t - 1, t + 1] {
            let next_ptr = realloc(ptr, Layout::from_size_align(size, 1).unwrap(), next_size);
            assert!(!next_ptr.is_null());
            assert_system_owned(next_ptr, next_size, "after late return_freed_buffers");
            let preserved = size.min(next_size);
            check_edges(slice::from_raw_parts(next_ptr, next_size), preserved, 0x42);
            fill_edges(slice::from_raw_parts_mut(next_ptr, next_size), 0x42);
            ptr = next_ptr;
            size = next_size;
        }
        dealloc(ptr, Layout::from_size_align(size, 1).unwrap());

        // Over-page alignment also stays sound in default mode.
        let page = libc::sysconf(libc::_SC_PAGESIZE) as usize;
        let align = page * 2;
        let layout = Layout::from_size_align(t + (2 << 20), align).unwrap();
        let aligned = alloc(layout);
        assert!(!aligned.is_null());
        assert_system_owned(aligned, t + (2 << 20), "default over-page align");
        assert_eq!((aligned as usize) % align, 0);
        dealloc(aligned, layout);

        // Random-operation model after late `return_freed_buffers()`: every block
        // must remain on `System` and preserve contents across alloc/zeroed/realloc/free.
        struct Slot {
            ptr: *mut u8,
            size: usize,
            align: usize,
            tag: u8,
        }
        let sizes = [
            64usize,
            4096,
            1 << 20,
            t - 1,
            t,
            t + 1,
            t + page,
            t + (2 << 20),
        ];
        let aligns = [1usize, 16, page, page * 2];
        let mut rng = XorShift64(0xDEAD_BEEF_9988_7766);
        let mut slots: Vec<Slot> = Vec::new();
        for step in 0..160usize {
            let op = rng.next_usize(10);
            if slots.is_empty() || (slots.len() < 8 && op < 4) {
                let sz = sizes[rng.next_usize(sizes.len())];
                let al = aligns[rng.next_usize(aligns.len())];
                let l = Layout::from_size_align(sz, al).unwrap();
                let zeroed = (op & 1) == 1;
                let p = if zeroed { alloc_zeroed(l) } else { alloc(l) };
                assert!(!p.is_null());
                assert_eq!((p as usize) % al, 0);
                assert_system_owned(p, sz, "default model alloc");
                let s = slice::from_raw_parts_mut(p, sz);
                if zeroed {
                    for i in (0..sz).step_by(4096) {
                        assert_eq!(s[i], 0);
                    }
                    assert_eq!(s[sz - 1], 0);
                }
                let tag = ((step * 19 + 3) & 0xff) as u8;
                fill_edges(s, tag);
                slots.push(Slot {
                    ptr: p,
                    size: sz,
                    align: al,
                    tag,
                });
            } else if op < 8 {
                let idx = rng.next_usize(slots.len());
                let slot = &mut slots[idx];
                check_edges(
                    slice::from_raw_parts(slot.ptr, slot.size),
                    slot.size,
                    slot.tag,
                );
                let next_sz = sizes[rng.next_usize(sizes.len())];
                let old_l = Layout::from_size_align(slot.size, slot.align).unwrap();
                let np = realloc(slot.ptr, old_l, next_sz);
                assert!(!np.is_null());
                assert_eq!((np as usize) % slot.align, 0);
                assert_system_owned(np, next_sz, "default model realloc");
                check_edges(
                    slice::from_raw_parts(np, next_sz),
                    slot.size.min(next_sz),
                    slot.tag,
                );
                let next_tag = slot.tag.wrapping_add(7);
                fill_edges(slice::from_raw_parts_mut(np, next_sz), next_tag);
                slot.ptr = np;
                slot.size = next_sz;
                slot.tag = next_tag;
            } else {
                let idx = rng.next_usize(slots.len());
                let slot = slots.swap_remove(idx);
                check_edges(
                    slice::from_raw_parts(slot.ptr, slot.size),
                    slot.size,
                    slot.tag,
                );
                assert_system_owned(slot.ptr, slot.size, "default model dealloc");
                dealloc(
                    slot.ptr,
                    Layout::from_size_align(slot.size, slot.align).unwrap(),
                );
            }
        }
        for slot in slots {
            check_edges(
                slice::from_raw_parts(slot.ptr, slot.size),
                slot.size,
                slot.tag,
            );
            assert_system_owned(slot.ptr, slot.size, "default model cleanup");
            dealloc(
                slot.ptr,
                Layout::from_size_align(slot.size, slot.align).unwrap(),
            );
        }
    }
}
