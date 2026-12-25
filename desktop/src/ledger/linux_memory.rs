//! Limits visible through the process's own Linux cgroup mounts.
use std::path::{Component, Path, PathBuf};

pub(super) struct Limits(Vec<(PathBuf, PathBuf)>);

impl Limits {
    fn discover(membership: &str, mountinfo: &str) -> Self {
        let mut files = Vec::new();
        for mount in mountinfo.lines() {
            let Some((before, after)) = mount.split_once(" - ") else {
                continue;
            };
            let mut fs = after.split_whitespace();
            let v2 = match (fs.next(), fs.next(), fs.next()) {
                (Some("cgroup2"), _, _) => true,
                (Some("cgroup"), _, Some(opts)) if opts.split(',').any(|c| c == "memory") => false,
                _ => continue,
            };
            let mut fields = before.split_whitespace().skip(3);
            let (Some(root), Some(point)) = (fields.next(), fields.next()) else {
                continue;
            };
            let unescape = |field: &str| {
                field
                    .replace(r"\040", " ")
                    .replace(r"\011", "\t")
                    .replace(r"\012", "\n")
                    .replace(r"\134", "\\")
            };
            let root = PathBuf::from(unescape(root));
            let point = PathBuf::from(unescape(point));
            for entry in membership.lines() {
                let mut parts = entry.splitn(3, ':');
                let (Some(id), Some(ctrl), Some(path)) = (parts.next(), parts.next(), parts.next())
                else {
                    continue;
                };
                if !(if v2 {
                    id == "0" && ctrl.is_empty()
                } else {
                    ctrl.split(',').any(|c| c == "memory")
                }) {
                    continue;
                }
                let Ok(rel) = Path::new(path).strip_prefix(&root) else {
                    continue;
                };
                if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
                    continue;
                }
                for ancestor in rel.ancestors() {
                    let dir = point.join(ancestor);
                    let (limit, usage) = if v2 {
                        ("memory.max", "memory.current")
                    } else {
                        ("memory.limit_in_bytes", "memory.usage_in_bytes")
                    };
                    files.push((dir.join(limit), dir.join(usage)));
                }
            }
        }
        Self(files)
    }

    fn bound(
        &self,
        host: Option<u64>,
        available: bool,
        read: impl Fn(&Path) -> Option<u64>,
    ) -> Option<u64> {
        host.into_iter()
            .chain(self.0.iter().filter_map(|(limit, usage)| {
                let limit = read(limit)?;
                Some(if available {
                    limit.saturating_sub(read(usage).unwrap_or(0))
                } else {
                    limit
                })
            }))
            .min()
    }

    pub(super) fn read(host: Option<u64>, available: bool) -> Option<u64> {
        use std::{fs, sync::OnceLock};
        static LIMITS: OnceLock<Limits> = OnceLock::new();
        let limits = LIMITS.get_or_init(|| {
            Self::discover(
                &fs::read_to_string("/proc/self/cgroup").unwrap_or_default(),
                &fs::read_to_string("/proc/self/mountinfo").unwrap_or_default(),
            )
        });
        limits.bound(host, available, |path| {
            fs::read_to_string(path).ok()?.trim().parse().ok()
        })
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
