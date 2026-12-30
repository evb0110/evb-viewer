//! Leaves unwanted tests out of the test program before the compiler spends memory on them.
//! `scripts/test-only.sh` names the wanted ones in EVB_TESTS, as `cargo test` filters.
//! Without EVB_TESTS every test is compiled.
use proc_macro::{Span, TokenStream, TokenTree};

#[proc_macro_attribute]
pub fn test(_: TokenStream, item: TokenStream) -> TokenStream {
    marked("#[::core::prelude::v1::test]", item)
}

#[proc_macro_attribute]
pub fn gpui_test(options: TokenStream, item: TokenStream) -> TokenStream {
    marked(
        &format!("#[::evb_test_gpui::original_test({options})]"),
        item,
    )
}

fn marked(attribute: &str, item: TokenStream) -> TokenStream {
    let wanted = std::env::var("EVB_TESTS").unwrap_or_default();
    if !wanted.trim().is_empty() && !keeps(&wanted, &Span::call_site().file(), &name(&item)) {
        return TokenStream::new();
    }
    let mut out: TokenStream = attribute.parse().expect("a valid attribute");
    out.extend(item);
    out
}

fn name(item: &TokenStream) -> String {
    let mut words = item.clone().into_iter();
    words
        .find(|word| matches!(word, TokenTree::Ident(word) if word.to_string() == "fn"))
        .and_then(|_| words.next())
        .map(|name| name.to_string())
        .unwrap_or_default()
}

/// Whether a filter may want this test. A macro knows its file but not its module, so a filter
/// that reaches into the file keeps all the file's tests. The test program applies it exactly.
fn keeps(wanted: &str, file: &str, name: &str) -> bool {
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

#[cfg(test)]
mod tests {
    use super::keeps;

    #[test]
    fn a_filter_keeps_every_test_it_can_run() {
        let find = "src/viewport/find.rs";
        for filter in [
            "opens_the_bar",
            "opens_the",
            "viewport::find",
            "viewport::find::tests::",
            "viewport::find::tests::opens_the_bar",
            "viewport::find::gesture_tests::another",
            "find",
            "absent opens_the_bar",
        ] {
            assert!(keeps(filter, find, "opens_the_bar"), "{filter}");
        }
        assert!(keeps("shell::tests::x", r"src\shell\mod.rs", "y"));
        assert!(keeps(
            "store::installed::tests::way_back",
            "src/store/installed/tests/way_back.rs",
            "y"
        ));
        assert!(keeps(
            "roundtrip::",
            "src/../tests/roundtrip/adapter.rs",
            "y"
        ));
    }

    #[test]
    fn a_filter_leaves_other_tests_out() {
        for filter in ["viewport::find", "store::tests::saves", "other_name"] {
            assert!(
                !keeps(filter, "src/viewport/tab.rs", "opens_the_bar"),
                "{filter}"
            );
        }
    }
}
