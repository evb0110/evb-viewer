/// Whether a filter may want this test. A macro knows its file but not its module, so a filter
/// that reaches into the file keeps all the file's tests. The test program applies it exactly.
pub fn keeps(wanted: &str, file: &str, name: &str) -> bool {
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
