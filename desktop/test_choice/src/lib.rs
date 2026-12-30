//! Leaves unwanted tests out of the test program before the compiler spends memory on them.
//! `scripts/test-only.sh` names the wanted ones in EVB_TESTS, as `cargo test` filters,
//! or a part of all tests as `2/3`.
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
