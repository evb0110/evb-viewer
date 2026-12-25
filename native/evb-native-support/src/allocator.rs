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
