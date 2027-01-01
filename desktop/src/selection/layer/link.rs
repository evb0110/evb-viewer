//! Resolve the catalog name and indirect page reference before a link
//! becomes actionable. Keep the PDF coordinates until the user follows it.
use super::{PageData, bounds_of};
use crate::{
    layout::{PageBox, page_transform},
    output::attachments::{Attachment, safe_char, save_label},
    page_labels::PageLabels,
    selection::Inventory,
    shell::catalog::Strings,
};
use icu_normalizer::DecomposingNormalizerBorrowed;
use serde_json::{Value, json};
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum LinkTarget {
    Page(usize, Destination),
    FirstPage,
    LastPage,
    NextPage,
    PrevPage,
    External(url::Url),
    /// The attached file at this place of the list, and its name there.
    Attachment(usize, String),
}

impl LinkTarget {
    pub(crate) fn label(&self, strings: &Strings, labels: &PageLabels) -> String {
        let key = match self {
            Self::Page(page, _) => {
                let name = labels.label(*page).unwrap_or_else(|| page.to_string());
                return strings
                    .text("searchResults.page")
                    .replace("{page}", &format!("\u{2068}{name}\u{2069}"));
            }
            Self::External(url) => return address(url),
            Self::Attachment(_, name) => return save_label(name, strings),
            Self::FirstPage => "pageDropdown.firstPage",
            Self::LastPage => "pageDropdown.lastPage",
            Self::NextPage => "pageDropdown.nextPage",
            Self::PrevPage => "pageDropdown.previousPage",
        };
        strings.text(key).to_owned()
    }
}

/// `text` as names are compared: in the letters of the list, with ligatures and accents taken
/// apart. Each byte has the place of its letter in `text`.
fn plain(text: &str) -> (String, Vec<usize>) {
    let nfkd = DecomposingNormalizerBorrowed::new_nfkd();
    let (mut plain, mut from) = (String::new(), Vec::new());
    for (at, c) in text.char_indices() {
        let listed = safe_char(c).or(c.is_whitespace().then_some(c));
        plain.extend(nfkd.normalize_iter(listed.into_iter()));
        from.resize(plain.len(), at);
    }
    (plain, from)
}

/// What opens the attached files on a page.
pub(super) struct Files {
    /// The names a page can print, in the form to compare, the longest first.
    names: Vec<(String, LinkTarget)>,
    /// Paper clips and links, by the id of the annotation.
    pub(super) links: HashMap<String, LinkTarget>,
}

impl Files {
    /// A word without an ending is no file name, and two files of one name cannot be told apart.
    pub(super) fn new(files: &[Attachment]) -> Self {
        let target = |at, file: &Attachment| LinkTarget::Attachment(at, file.name.clone());
        let mut names: Vec<_> = (files.iter().enumerate())
            .filter(|(_, file)| std::path::Path::new(&file.name).extension().is_some())
            .map(|(at, file)| (plain(&file.name).0, target(at, file)))
            .collect();
        names.sort_by(|(a, _), (b, _)| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        let alone = names
            .chunk_by(|a, b| a.0 == b.0)
            .filter(|same| same.len() == 1);
        let names = alone.flatten().cloned().collect();
        let links = files.iter().enumerate().flat_map(|(at, file)| {
            let ids = file.links.iter().cloned();
            ids.map(move |id| (id, target(at, file)))
        });
        Self {
            names,
            links: links.collect(),
        }
    }
}

/// Where `page` has the whole name of a file, not a part of a longer name or an address.
pub(super) fn named_files(page: &Inventory, files: &Files) -> Vec<([f64; 4], LinkTarget)> {
    let joins = |c: char| c.is_alphanumeric() || "_-+.~/\\@=&%#$".contains(c);
    let text = page.text();
    let (letters, from) = plain(text);
    let mut places = Vec::new();
    for (wanted, file) in &files.names {
        for (at, _) in letters.match_indices(wanted) {
            let (start, last) = (from[at], from[at + wanted.len() - 1]);
            let end = last + text[last..].chars().next().map_or(0, char::len_utf8);
            let mut after = text[end..].chars();
            let goes_on = match after.next() {
                // The end of a sentence, or one more ending.
                Some('.') => after.next().is_some_and(char::is_alphanumeric),
                next => next.is_some_and(joins),
            };
            if goes_on || text[..start].chars().next_back().is_some_and(joins) {
                continue;
            }
            let units = page.utf16_at_byte(start).zip(page.utf16_at_byte(end));
            let quads = units.and_then(|(start, end)| page.match_quads(start, end, false));
            if let Some(r) = quads.and_then(|q| bounds_of(&q, [1., 0., 0., 1., 0., 0.], 1.)) {
                places.push(([r.x0, r.y0, r.x1, r.y1], file.clone()));
            }
        }
    }
    places
}

/// Three lines of a tooltip hold about this many characters.
const ADDRESS: usize = 120;
/// Of a longer host its end is shown: that part names the owner.
const HOST: usize = 90;

fn cut(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let kept: String = text.chars().take(limit - 1).collect();
    format!("{kept}\u{2026}")
}

/// A web address in at most three lines. Its host always shows, also behind a
/// long user name that poses as one.
pub(crate) fn address(url: &url::Url) -> String {
    let whole = url.as_str();
    let named = !url.username().is_empty() || url.password().is_some();
    let Some(host) = url.host_str().filter(|_| named || whole.len() > ADDRESS) else {
        return cut(whole, ADDRESS);
    };
    let host = match host.len().checked_sub(HOST).and_then(|at| host.get(at..)) {
        Some(end) if host.len() > HOST => format!("\u{2026}{end}"),
        _ => host.to_owned(),
    };
    let port = url
        .port()
        .map_or_else(String::new, |port| format!(":{port}"));
    let start = format!(
        "{}://{}{host}{port}",
        url.scheme(),
        if named { "\u{2026}@" } else { "" }
    );
    cut(
        &format!("{start}{}", &url[url::Position::BeforePath..]),
        ADDRESS,
    )
}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub(crate) struct Destination {
    pub(crate) xyz: bool,
    left: Option<f64>,
    top: Option<f64>,
    /// FitR's opposite corner: right, bottom.
    far: Option<[f64; 2]>,
}

impl Destination {
    fn parse(dest: &Value) -> Self {
        Self::coordinates(dest[1]["name"].as_str(), dest, 2)
    }

    pub fn bookmark(dest: &Value) -> Self {
        Self::coordinates(dest["kind"].as_str(), &dest["coordinates"], 0)
    }

    fn coordinates(kind: Option<&str>, values: &Value, offset: usize) -> Self {
        let number = |i: usize| values[offset + i].as_f64();
        let mut dest = Self::default();
        match kind {
            Some("XYZ") => {
                dest.xyz = true;
                dest.left = number(0);
                dest.top = number(1);
            }
            Some("FitH" | "FitBH") => dest.top = number(0),
            Some("FitV" | "FitBV") => dest.left = number(0),
            Some("FitR") => {
                dest.left = number(0);
                dest.top = number(3);
                dest.far = number(2).zip(number(1)).map(|(x, y)| [x, y]);
            }
            _ => {}
        }
        dest
    }

    pub fn centred(self) -> bool {
        self.far.is_some()
    }

    pub fn retaining(mut self, current: impl FnOnce() -> Option<[f64; 2]>) -> Self {
        if self.xyz
            && (self.left.is_none() || self.top.is_none())
            && let Some([x, y]) = current()
        {
            self.left.get_or_insert(x);
            self.top.get_or_insert(y);
        }
        self
    }

    /// Each displayed axis depends on just one PDF axis, even on a quarter turn.
    /// Centre a rectangle across the view and start at its upper edge.
    pub fn fractions(self, page: PageBox, rotation: u16) -> [Option<f64>; 2] {
        let ([a, b, c, d, x, y], width, height) = page_transform(
            page.view_box,
            page.user_unit,
            1.,
            (page.rotation + rotation) % 360,
        );
        let axis = |u: f64, v: f64, offset: f64, size: f64, horizontal: bool| {
            let (first, far, scale) = if u != 0. {
                (self.left?, self.far.map(|p| p[0]), u)
            } else {
                (self.top?, self.far.map(|p| p[1]), v)
            };
            let project = |value: f64| (scale * value + offset) / size;
            let start = project(first);
            Some(match far.map(project) {
                Some(end) if horizontal => (start + end) / 2.,
                Some(end) => start.min(end),
                None => start,
            })
        };
        [axis(a, c, x, width, true), axis(b, d, y, height, false)]
    }
}

#[derive(Clone, Debug)]
pub(super) enum Target {
    Named(String),
    Reference(Value, Destination),
    Ready(LinkTarget),
    None,
}

impl Target {
    pub(super) fn bytes(&self) -> usize {
        size_of::<Self>()
            + match self {
                Self::Named(name) => name.capacity(),
                Self::Reference(value, _) => value.to_string().len(),
                Self::Ready(LinkTarget::External(url)) => url.as_str().len(),
                Self::Ready(LinkTarget::Attachment(_, name)) => name.capacity(),
                Self::Ready(_) | Self::None => 0,
            }
    }

    pub(super) fn annotation(
        dest: Option<Value>,
        url: Option<String>,
        action: Option<String>,
    ) -> Self {
        if let Some(url) = url {
            return crate::selection::external_url(&url)
                .map_or(Self::None, |url| Self::Ready(LinkTarget::External(url)));
        }
        if let Some(dest) = dest {
            return match dest {
                Value::String(name) if !name.trim().is_empty() => Self::Named(name),
                _ => Self::destination(dest),
            };
        }
        Self::Ready(match action.as_deref() {
            Some("FirstPage") => LinkTarget::FirstPage,
            Some("LastPage") => LinkTarget::LastPage,
            Some("NextPage") => LinkTarget::NextPage,
            Some("PrevPage") => LinkTarget::PrevPage,
            _ => return Self::None,
        })
    }

    fn destination(dest: Value) -> Self {
        let at = Destination::parse(&dest);
        let first = &dest[0];
        if let Some(index) = first.as_u64() {
            Self::Ready(LinkTarget::Page(index as usize + 1, at))
        } else if first.get("num").is_some() {
            Self::Reference(first.clone(), at)
        } else {
            Self::None
        }
    }

    pub(super) fn query(&self) -> Option<Value> {
        match self {
            Self::Named(name) => Some(json!({"kind":"destination","name":name})),
            Self::Reference(reference, _) => Some(json!({"kind":"pageIndex","ref":reference})),
            _ => None,
        }
    }

    pub(super) fn resolve(&mut self, data: Option<PageData>) {
        *self = match (&*self, data) {
            (Self::Named(_), Some(PageData::Destination(dest))) => Self::destination(dest),
            (Self::Reference(_, at), Some(PageData::PageIndex(Some(index)))) => {
                Self::Ready(LinkTarget::Page(index + 1, *at))
            }
            _ => Self::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::address;

    #[test]
    fn a_long_address_keeps_its_host_in_sight() {
        let shown = |raw: &str| address(&url::Url::parse(raw).unwrap());
        assert_eq!(
            shown("https://example.org/a?b#c"),
            "https://example.org/a?b#c"
        );
        assert_eq!(shown("mailto:a@example.org"), "mailto:a@example.org");
        let path = shown(&format!("https://example.org:8080/{}", "a".repeat(200)));
        assert!(path.starts_with("https://example.org:8080/aaa"), "{path}");
        assert_eq!(path.chars().count(), 120);
        assert_eq!(
            shown("https://user:pass@example.org/x"),
            "https://\u{2026}@example.org/x"
        );
        // A user name that poses as the host does not hide the real one.
        let posing = shown(&format!(
            "https://example.com{}@evil.example/x",
            "-".repeat(200)
        ));
        assert_eq!(posing, "https://\u{2026}@evil.example/x");
        let deep = shown(&format!("https://{}evil.example/x", "www.".repeat(40)));
        assert!(deep.ends_with("www.evil.example/x"), "{deep}");
        assert!(deep.chars().count() <= 120);
    }
}
