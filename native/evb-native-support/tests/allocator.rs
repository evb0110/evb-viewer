//! The setting is the process's, so this file holds one test.
#![cfg(all(target_os = "linux", target_env = "gnu"))]

fn resident_mib() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|l| l.starts_with("VmRSS:")).unwrap();
    line.split_whitespace()
        .nth(1)
        .unwrap()
        .parse::<u64>()
        .unwrap()
        / 1024
}

#[test]
fn freed_rasters_leave_no_resident_memory() {
    evb_native_support::allocator::return_freed_buffers();
    drop(std::hint::black_box(vec![1u8; 24 << 20]));
    let before = resident_mib();
    // Measured from here: an allocation of the measurement in the thread would hide the fault.
    std::thread::spawn(|| {
        let rasters: Vec<_> = (0..40).map(|_| vec![1u8; 1 << 20]).collect();
        drop(std::hint::black_box(rasters));
    })
    .join()
    .unwrap();
    let kept = resident_mib().saturating_sub(before);
    assert!(
        kept < 10,
        "{kept} MiB stay resident after 40 rasters are freed"
    );

    // Blocks below M_MMAP_THRESHOLD (128 KiB) stay in glibc arenas until
    // `trim_allocator()` runs.
    let before_small = resident_mib();
    let small: Vec<_> = (0..1024).map(|_| vec![1u8; 64 << 10]).collect();
    assert!(resident_mib().saturating_sub(before_small) >= 48);
    drop(std::hint::black_box(small));
    evb_native_support::allocator::trim_allocator();
    let kept_small = resident_mib().saturating_sub(before_small);
    assert!(
        kept_small < 10,
        "{kept_small} MiB stay resident after trimming 64 MiB of sub-threshold blocks"
    );
}
