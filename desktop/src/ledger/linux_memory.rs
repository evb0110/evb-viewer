//! Limits visible through the process's own Linux cgroup mounts.
use std::path::Path;

pub(super) struct Limits;

impl Limits {
    fn discover(_membership: &str, _mountinfo: &str) -> Self {
        Self
    }

    fn bound(
        &self,
        host: Option<u64>,
        _available: bool,
        _read: impl Fn(&Path) -> Option<u64>,
    ) -> Option<u64> {
        host
    }

    pub(super) fn read(host: Option<u64>, available: bool) -> Option<u64> {
        use std::{fs, sync::OnceLock};
        static LIMITS: OnceLock<Limits> = OnceLock::new();
        let limits = LIMITS.get_or_init(|| Self::discover(
            &fs::read_to_string("/proc/self/cgroup").unwrap_or_default(),
            &fs::read_to_string("/proc/self/mountinfo").unwrap_or_default(),
        ));
        limits.bound(host, available, |path| fs::read_to_string(path).ok()?.trim().parse().ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const GIB: u64 = 1 << 30;

    #[test]
    fn job_in_v2_subgroup_obeys_parent_limit_and_siblings_usage() {
        let limits = Limits::discover("0::/scope/leaf", "1 2 0:3 / /cg rw - cgroup2 cgroup rw");
        let read = |path: &Path| match path.to_str()? {
            "/cg/scope/leaf/memory.max" => Some(8 * GIB),
            "/cg/scope/leaf/memory.current" => Some(GIB),
            "/cg/scope/memory.max" => Some(2 * GIB),
            "/cg/scope/memory.current" => Some(GIB + GIB / 2),
            _ => None,
        };
        assert_eq!(limits.bound(Some(32 * GIB), false, read), Some(2 * GIB));
        assert_eq!(limits.bound(Some(24 * GIB), true, read), Some(GIB / 2));
        assert_eq!(limits.bound(Some(GIB / 4), true, read), Some(GIB / 4));
    }

    #[test]
    fn v1_subtree_mount_resolves_membership_relative_to_mount_root() {
        let limits = Limits::discover(
            "3:cpu:/x\n4:memory:/containers/a/worker",
            "5 6 0:7 /containers/a /private/mem rw - cgroup cgroup rw,memory",
        );
        let read = |path: &Path| match path.to_str()? {
            "/private/mem/memory.limit_in_bytes" => Some(3 * GIB),
            "/private/mem/memory.usage_in_bytes" => Some(4 * GIB),
            _ => None,
        };
        assert_eq!(limits.bound(Some(32 * GIB), false, read), Some(3 * GIB));
        assert_eq!(limits.bound(Some(24 * GIB), true, read), Some(0));
    }
}
