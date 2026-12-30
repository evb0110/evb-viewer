/// Whether a filter may want this test. A macro knows its file but not its module, so a filter
/// that reaches into the file keeps all the file's tests. The test program applies it exactly.
/// Some tests start the test program again to run a helper. Name such a helper `*_child`: it is
/// always kept.
pub fn keeps(wanted: &str, file: &str, name: &str) -> bool {
    if name.ends_with("_child") {
        return true;
    }
    if let Some((first, last, parts)) = part(wanted) {
        return (first..=last).contains(&(hash(name) % parts + 1));
    }
    let file = file.replace('\\', "/");
    let module = file.strip_suffix(".rs").unwrap_or(&file);
    let module = path(
        module
            .split('/')
            .filter(|part| !matches!(*part, "src" | "main" | "mod" | "." | "..")),
    );
    wanted.split_whitespace().any(|filter| {
        let last = filter.rsplit("::").find(|part| !part.is_empty());
        let filter = path(filter.split("::"));
        last.is_some_and(|last| name.contains(last))
            || module.contains(&filter)
            || filter.starts_with(&module)
    })
}

fn path<'a>(parts: impl Iterator<Item = &'a str>) -> String {
    let parts: Vec<_> = parts
        .filter(|part| !part.is_empty() && *part != "tests")
        .collect();
    parts.join("::")
}

/// `3/5` is the third of five parts, `1-2/5` the first two. Together they hold every test once.
pub fn part(wanted: &str) -> Option<(u64, u64, u64)> {
    let (range, parts) = wanted.trim().split_once('/')?;
    let (first, last) = range.split_once('-').unwrap_or((range, range));
    let (first, last, parts) = (first.parse().ok()?, last.parse().ok()?, parts.parse().ok()?);
    (1 <= first && first <= last && last <= parts).then_some((first, last, parts))
}

/// FNV-1a, folded because its low bits alone spread names unevenly.
fn hash(name: &str) -> u64 {
    let hash = name.bytes().fold(0xcbf2_9ce4_8422_2325, |hash: u64, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
    });
    hash ^ (hash >> 32)
}
