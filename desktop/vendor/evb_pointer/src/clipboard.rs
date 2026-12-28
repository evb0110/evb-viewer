//! What the program wants from the clipboard. GPUI's read has no parameter for it, and the owner
//! may need seconds for a picture that a text field throws away.
use std::cell::Cell;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Wanted {
    /// The text, or the picture when the owner has no text.
    #[default]
    Any,
    Text,
    Picture,
}

thread_local! {
    static CURRENT: Cell<Wanted> = const { Cell::new(Wanted::Any) };
}

/// Read by the platform while it reads the clipboard. A platform that has both at hand ignores it.
pub fn wanted() -> Wanted {
    CURRENT.get()
}

impl Wanted {
    pub fn read<T>(self, read: impl FnOnce() -> T) -> T {
        CURRENT.set(self);
        let item = read();
        CURRENT.set(Wanted::Any);
        item
    }
}

// EVB: GPUI transports the prepared native HTML bytes in otherwise opaque metadata.
const HTML: &str = "evb-review-html:";

pub fn html(metadata: Option<&String>) -> Option<&str> {
    metadata?.strip_prefix(HTML)
}

pub fn review_metadata(fragment: String) -> String {
    #[cfg(target_os = "windows")]
    let fragment = cf_html(&fragment);
    #[cfg(not(target_os = "windows"))]
    let fragment = format!(r#"<meta charset="utf-8">{fragment}"#);
    format!("{HTML}{fragment}")
}

#[cfg(any(test, target_os = "windows"))]
fn cf_html(fragment: &str) -> String {
    const START: &str = "<html><body><!--StartFragment-->";
    const END: &str = "<!--EndFragment--></body></html>";
    let header = |a, b, c, d| {
        format!(
            "Version:1.0\r\nStartHTML:{a:010}\r\nEndHTML:{b:010}\r\nStartFragment:{c:010}\r\nEndFragment:{d:010}\r\n"
        )
    };
    let start = header(0usize, 0, 0, 0).len();
    let first = start + START.len();
    let last = first + fragment.len();
    let prefix = header(start, last + END.len(), first, last);
    format!("{prefix}{START}{fragment}{END}\0")
}

#[test]
fn cf_html_offsets_are_utf8_bytes() {
    let fragment = "<p dir=\"rtl\">مرحبا 🌎</p>";
    let data = cf_html(fragment);
    let offsets: Vec<usize> = data
        .lines()
        .skip(1)
        .take(4)
        .map(|line| line.split_once(':').unwrap().1.parse().unwrap())
        .collect();
    assert_eq!(&data[offsets[2]..offsets[3]], fragment);
    assert_eq!(
        &data[offsets[0]..offsets[1]],
        format!("<html><body><!--StartFragment-->{fragment}<!--EndFragment--></body></html>")
    );
    assert_eq!(&data[offsets[1]..], "\0");
    assert!(html(Some(&"ordinary metadata".to_owned())).is_none());
}
