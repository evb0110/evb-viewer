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
        assert_eq!((aligned as usize) % align, 0);
        dealloc(aligned, layout);
    }
}
