use std::alloc::{GlobalAlloc, Layout, System};

/// Keeps the allocator returning freed large rasters to the OS immediately in a
/// process that stays open (such as `evb-engine view`).
///
/// - On glibc Linux, sets `M_MMAP_THRESHOLD` to glibc's initial 128 KiB so the
///   dynamic threshold does not rise and retain freed rasters in arenas.
/// - On macOS, enables direct `mmap`/`munmap` for `>= 8 MiB` allocations in
///   [`EngineAllocator`] so giant decode buffers bypass `libmalloc`'s
///   `MallocLargeCache`. One-shot batch jobs (`evb-engine run`) leave this off
///   to avoid multi-threaded `mmap` page-fault and TLB-shootdown overhead.
///
/// Call before the first worker thread or large (`>= 8 MiB`) allocation starts.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn return_freed_buffers() {
    // SAFETY: mallopt only changes allocator settings.
    unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, 128 * 1024);
    }
}

/// Keeps the allocator returning freed large rasters to the OS immediately in a
/// process that stays open (such as `evb-engine view`).
///
/// On macOS, latches [`EngineAllocator`] into direct `mmap`/`munmap` mode for
/// `>=` [`MACOS_LARGE_MMAP_THRESHOLD`] allocations (`align <= page_size`) so
/// giant decode buffers bypass `libmalloc`'s `MallocLargeCache`. If a `>= 8 MiB`
/// allocation has already occurred before this call, this is a safe no-op so
/// live `System` allocations are never freed with `munmap`.
#[cfg(target_os = "macos")]
pub fn return_freed_buffers() {
    macos::enable_large_mmap();
}

#[cfg(not(any(all(target_os = "linux", target_env = "gnu"), target_os = "macos")))]
pub fn return_freed_buffers() {}

/// Returns free pages held by the platform heap back to the OS after a large
/// cache release (such as `evb-engine view` handling `Request::Release`).
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn trim_allocator() {
    // SAFETY: glibc's malloc_trim(0) is thread-safe and only releases free
    // arena pages back to the kernel.
    unsafe {
        libc::malloc_trim(0);
    }
}

#[cfg(target_os = "macos")]
pub fn trim_allocator() {
    extern "C" {
        fn malloc_zone_pressure_relief(zone: *mut libc::c_void, goal: libc::size_t)
            -> libc::size_t;
    }
    // SAFETY: passing a null zone asks libmalloc to relieve pressure across all zones.
    unsafe {
        malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
    }
}

#[cfg(windows)]
pub fn trim_allocator() {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetProcessHeap() -> *mut std::ffi::c_void;
        fn HeapCompact(heap: *mut std::ffi::c_void, flags: u32) -> usize;
    }
    // SAFETY: compacting the default process heap with flags = 0 is thread-safe.
    unsafe {
        let heap = GetProcessHeap();
        if !heap.is_null() {
            HeapCompact(heap, 0);
        }
    }
}

#[cfg(not(any(
    all(target_os = "linux", target_env = "gnu"),
    target_os = "macos",
    windows
)))]
pub fn trim_allocator() {}

#[cfg(any(target_os = "macos", test))]
const LARGE_MMAP_THRESHOLD: usize = 8 * 1024 * 1024;

/// Size at which macOS allocations bypass `libmalloc`'s `MallocLargeCache` and
/// map anonymous pages directly once [`return_freed_buffers`] has been called
/// (`evb-engine view`), so repeated huge decode rasters return to the OS
/// immediately on drop without slowing normal reading or multi-threaded batch
/// runs (`evb-engine run`).
#[cfg(target_os = "macos")]
pub const MACOS_LARGE_MMAP_THRESHOLD: usize = LARGE_MMAP_THRESHOLD;

#[cfg(any(target_os = "macos", test))]
#[inline]
fn round_mmap_len(size: usize, align: usize, page: usize) -> Option<usize> {
    if size < LARGE_MMAP_THRESHOLD || align > page {
        return None;
    }
    size.checked_add(page - 1)
        .map(|n| n & !(page - 1))
        .filter(|&len| len > 0)
}

/// Engine global allocator.
///
/// On macOS, once [`return_freed_buffers`] is called at startup before any
/// `>= 8 MiB` allocation, large page-aligned allocations (`>= 8 MiB`) bypass
/// `MallocLargeCache` via `mmap`/`munmap` (with in-place `mach_vm_allocate` /
/// zero-copy `mach_vm_copy` growth and in-place tail `munmap` shrink) so
/// repeated huge image decodes do not retain ~128 MiB per draw. Without
/// [`return_freed_buffers`] (and on all non-macOS targets), this delegates
/// directly to [`System`].
pub struct EngineAllocator;

#[cfg(target_os = "macos")]
mod macos {
    use super::{round_mmap_len, Layout, System, MACOS_LARGE_MMAP_THRESHOLD};
    use std::alloc::GlobalAlloc;
    use std::ptr;
    use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

    const STATE_UNLATCHED: u8 = 0;
    const STATE_DISABLED: u8 = 1;
    const STATE_ENABLED: u8 = 2;
    const VM_FLAGS_FIXED: libc::c_int = 0;

    static MMAP_STATE: AtomicU8 = AtomicU8::new(STATE_UNLATCHED);
    static PAGE_SIZE: AtomicUsize = AtomicUsize::new(0);

    extern "C" {
        static mach_task_self_: libc::c_uint;
        fn mach_vm_allocate(
            target: libc::c_uint,
            address: *mut u64,
            size: u64,
            flags: libc::c_int,
        ) -> libc::c_int;
        fn mach_vm_copy(
            target_task: libc::c_uint,
            source_address: u64,
            size: u64,
            dest_address: u64,
        ) -> libc::c_int;
    }

    pub(super) fn enable_large_mmap() {
        let _ = MMAP_STATE.compare_exchange(
            STATE_UNLATCHED,
            STATE_ENABLED,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }

    #[inline]
    fn large_mmap_enabled() -> bool {
        match MMAP_STATE.load(Ordering::Acquire) {
            STATE_ENABLED => true,
            STATE_DISABLED => false,
            _ => match MMAP_STATE.compare_exchange(
                STATE_UNLATCHED,
                STATE_DISABLED,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => false,
                Err(actual) => actual == STATE_ENABLED,
            },
        }
    }

    #[cold]
    #[inline(never)]
    fn query_page_size() -> usize {
        // SAFETY: sysconf(_SC_PAGESIZE) is thread-safe and does not allocate.
        let queried = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let size = if queried > 0 && (queried as usize).is_power_of_two() {
            queried as usize
        } else if cfg!(target_arch = "aarch64") {
            16_384
        } else {
            4_096
        };
        PAGE_SIZE.store(size, Ordering::Relaxed);
        size
    }

    #[inline]
    fn page_size() -> usize {
        let cached = PAGE_SIZE.load(Ordering::Relaxed);
        if cached != 0 {
            cached
        } else {
            query_page_size()
        }
    }

    #[inline]
    fn mmap_len(layout: Layout) -> Option<usize> {
        if layout.size() < MACOS_LARGE_MMAP_THRESHOLD || !large_mmap_enabled() {
            return None;
        }
        round_mmap_len(layout.size(), layout.align(), page_size())
    }

    unsafe fn mmap_anon(len: usize) -> *mut u8 {
        if len == 0 || len > isize::MAX as usize {
            return ptr::null_mut();
        }
        let ptr = libc::mmap(
            ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANON,
            -1,
            0,
        );
        if ptr == libc::MAP_FAILED {
            ptr::null_mut()
        } else {
            ptr.cast::<u8>()
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) unsafe fn alloc_large(layout: Layout) -> *mut u8 {
        if let Some(len) = mmap_len(layout) {
            return mmap_anon(len);
        }
        System.alloc(layout)
    }

    #[cold]
    #[inline(never)]
    pub(super) unsafe fn alloc_zeroed_large(layout: Layout) -> *mut u8 {
        if let Some(len) = mmap_len(layout) {
            // Anonymous mmap pages on macOS are guaranteed zero-initialized by the kernel.
            return mmap_anon(len);
        }
        System.alloc_zeroed(layout)
    }

    #[cold]
    #[inline(never)]
    pub(super) unsafe fn dealloc_large(ptr: *mut u8, layout: Layout) {
        if let Some(len) = mmap_len(layout) {
            let _ = libc::munmap(ptr.cast::<libc::c_void>(), len);
            return;
        }
        System.dealloc(ptr, layout);
    }

    #[cold]
    #[inline(never)]
    pub(super) unsafe fn realloc_large(ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let old_mmap = mmap_len(layout);
        let Ok(new_layout) = Layout::from_size_align(new_size, layout.align()) else {
            return ptr::null_mut();
        };
        let new_mmap = mmap_len(new_layout);
        match (old_mmap, new_mmap) {
            (None, None) => System.realloc(ptr, layout, new_size),
            (Some(old_len), Some(new_len)) if old_len == new_len => ptr,
            (Some(old_len), Some(new_len)) if new_len < old_len => {
                if libc::munmap(ptr.add(new_len).cast::<libc::c_void>(), old_len - new_len) == 0 {
                    ptr
                } else {
                    // On XNU, `munmap` of contiguous private anonymous pages is
                    // noninterruptible; a non-zero return means the original
                    // extent cannot be guaranteed intact, so fail closed rather
                    // than unmapping `[ptr, ptr + old_len)` a second time.
                    std::process::abort()
                }
            }
            (Some(old_len), Some(new_len)) => {
                // Mirror libmalloc's in-place large growth first so small-step
                // `reserve_exact` loops do not copy every accumulated VM entry
                // via `mach_vm_copy` on each step. `VM_FLAGS_FIXED` (without
                // `VM_FLAGS_OVERWRITE`) fails safely if the tail address is in use.
                if new_len <= isize::MAX as usize && (ptr as usize).checked_add(new_len).is_some() {
                    let tail = (ptr as usize + old_len) as u64;
                    let mut addr = tail;
                    let delta = (new_len - old_len) as u64;
                    if mach_vm_allocate(mach_task_self_, &mut addr, delta, VM_FLAGS_FIXED) == 0 {
                        debug_assert_eq!(addr, tail);
                        return ptr;
                    }
                }
                let new_ptr = mmap_anon(new_len);
                if !new_ptr.is_null() {
                    let copy_len = old_len.min(new_len);
                    let kr = mach_vm_copy(
                        mach_task_self_,
                        ptr as usize as u64,
                        copy_len as u64,
                        new_ptr as usize as u64,
                    );
                    if kr != 0 {
                        ptr::copy_nonoverlapping(ptr, new_ptr, layout.size().min(new_size));
                    }
                    let _ = libc::munmap(ptr.cast::<libc::c_void>(), old_len);
                }
                new_ptr
            }
            (None, Some(new_len)) => {
                let new_ptr = mmap_anon(new_len);
                if !new_ptr.is_null() {
                    ptr::copy_nonoverlapping(ptr, new_ptr, layout.size().min(new_size));
                    System.dealloc(ptr, layout);
                }
                new_ptr
            }
            (Some(old_len), None) => {
                let new_ptr = System.alloc(new_layout);
                if !new_ptr.is_null() {
                    ptr::copy_nonoverlapping(ptr, new_ptr, layout.size().min(new_size));
                    let _ = libc::munmap(ptr.cast::<libc::c_void>(), old_len);
                }
                new_ptr
            }
        }
    }
}

unsafe impl GlobalAlloc for EngineAllocator {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        #[cfg(target_os = "macos")]
        if layout.size() >= MACOS_LARGE_MMAP_THRESHOLD {
            return macos::alloc_large(layout);
        }
        System.alloc(layout)
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        #[cfg(target_os = "macos")]
        if layout.size() >= MACOS_LARGE_MMAP_THRESHOLD {
            return macos::alloc_zeroed_large(layout);
        }
        System.alloc_zeroed(layout)
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        #[cfg(target_os = "macos")]
        if layout.size() >= MACOS_LARGE_MMAP_THRESHOLD {
            macos::dealloc_large(ptr, layout);
            return;
        }
        System.dealloc(ptr, layout);
    }

    #[inline]
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        #[cfg(target_os = "macos")]
        if layout.size() >= MACOS_LARGE_MMAP_THRESHOLD || new_size >= MACOS_LARGE_MMAP_THRESHOLD {
            return macos::realloc_large(ptr, layout, new_size);
        }
        System.realloc(ptr, layout, new_size)
    }
}

#[cfg(test)]
mod tests {
    use super::{round_mmap_len, LARGE_MMAP_THRESHOLD};

    #[test]
    fn round_mmap_len_handles_4k_and_16k_pages_alignments_and_isize_max_overflow() {
        let t = LARGE_MMAP_THRESHOLD;
        for page in [4_096usize, 16_384, 65_536] {
            assert_eq!(round_mmap_len(0, 1, page), None);
            assert_eq!(round_mmap_len(t - 1, 1, page), None);
            assert_eq!(round_mmap_len(t, 1, page), Some(t));
            assert_eq!(round_mmap_len(t, page, page), Some(t));
            assert_eq!(round_mmap_len(t, page * 2, page), None);
            assert_eq!(round_mmap_len(t + 1, 1, page), Some(t + page));
            assert_eq!(round_mmap_len(t + page - 1, 1, page), Some(t + page));
            assert_eq!(round_mmap_len(t + page, 1, page), Some(t + page));
            assert_eq!(round_mmap_len(t + page + 1, 1, page), Some(t + page * 2));

            // Largest valid size whose page-rounded length stays <= isize::MAX.
            let max_in_isize = (isize::MAX as usize) & !(page - 1);
            assert_eq!(round_mmap_len(max_in_isize, page, page), Some(max_in_isize));
            // Crossing the last page before isize::MAX rounds to isize::MAX + 1
            // without overflowing usize (rejected cleanly by `mmap_anon`).
            assert_eq!(
                round_mmap_len(max_in_isize + 1, 1, page),
                Some((isize::MAX as usize) + 1)
            );
            assert_eq!(
                round_mmap_len(isize::MAX as usize, 1, page),
                Some((isize::MAX as usize) + 1)
            );
            // Near usize::MAX must return None rather than wrapping to 0.
            assert_eq!(round_mmap_len(usize::MAX, 1, page), None);
            assert_eq!(round_mmap_len(usize::MAX - (page - 2), 1, page), None);
        }

        // Alignment 8 KiB is > 4 KiB (System) but <= 16 KiB (mmap).
        assert_eq!(round_mmap_len(t, 8_192, 4_096), None);
        assert_eq!(round_mmap_len(t, 8_192, 16_384), Some(t));
    }
}
