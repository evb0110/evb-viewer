//! Leaves unwanted tests out of the test program before the compiler spends memory on them.
//! `scripts/test-only.sh` names the wanted ones in EVB_TESTS, as `cargo test` filters,
//! or a part of all tests as `1-2/5`.
//! Without EVB_TESTS every test is compiled.
mod choice;

use choice::keeps;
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
    let name = name(&item);
    if !wanted.trim().is_empty() && !keeps(&wanted, &Span::call_site().file(), &name) {
        return if choice::part(&wanted).is_some() {
            stub(&name, item)
        } else {
            TokenStream::new()
        };
    }
    let mut out: TokenStream = attribute.parse().expect("a valid attribute");
    out.extend(item);
    out
}

/// Keeps the name of a test that is in another part, so that every part can list all tests.
fn stub(name: &str, item: TokenStream) -> TokenStream {
    let mut out = TokenStream::new();
    let mut words = item.into_iter().peekable();
    while let Some(hash) = words.next_if(|word| word.to_string() == "#") {
        let attribute = words.next().expect("an attribute");
        if attribute.to_string().starts_with("[cfg") {
            out.extend([hash, attribute]);
        }
    }
    let test = format!("#[::core::prelude::v1::test] #[ignore] fn {name}_in_another_part() {{}}");
    out.extend(test.parse::<TokenStream>().expect("a valid test"));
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
