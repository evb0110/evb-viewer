/// Keeps glibc returning a freed raster to the system at once in a process that stays open.
/// By default the first large buffer freed raises the size up to which buffers share an arena,
/// and the arena then keeps them. Setting the size, here to glibc's own start value, turns the
/// raising off. Call it before the first thread starts.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn return_freed_buffers() {
    // SAFETY: mallopt only changes allocator settings.
    unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, 128 * 1024);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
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
