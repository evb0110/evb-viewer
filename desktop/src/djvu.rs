//! DjVu documents in a view session (M06). The UI decides which siblings an
//! indirect document may read: every component its index names must be a
//! plain file name that resolves, after links, inside the index's own folder,
//! as `resolveDjvuIndirectComponents` requires in the Electron app. A sibling
//! that is absent is not granted, and the engine refuses its page alone.
use crate::{
    application::grant::Grant,
    engine::{ComponentGrant, DjvuDocument, Error, Reply},
    session::Session,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

/// Whether the window opens `path` as DjVu. The UI reads no document bytes
/// (D09), so it goes by the name; the engine checks the content.
pub fn is_djvu(path: &Path) -> bool {
    let extension = crate::application::extension(path);
    extension.eq_ignore_ascii_case("djvu") || extension.eq_ignore_ascii_case("djv")
}

/// Grants for the components an indirect index names, in index order.
pub fn grants(
    index: &Path,
    names: impl IntoIterator<Item = String>,
) -> Result<Vec<ComponentGrant>, Error> {
    let outside = || {
        Error::new(
            "component",
            "the indirect DjVu names a component outside its folder",
        )
    };
    let index = fs::canonicalize(index)?;
    let folder = index.parent().ok_or_else(outside)?;
    let mut seen = BTreeSet::new();
    let mut grants = Vec::new();
    for name in names {
        let plain = Path::new(&name)
            .file_name()
            .is_some_and(|file| file == name.as_str())
            && !name.contains(['/', '\\'])
            && name != "."
            && name != "..";
        if !plain {
            return Err(outside());
        }
        if !seen.insert(name.clone()) {
            continue;
        }
        let path = match fs::canonicalize(folder.join(&name)) {
            Ok(path) => path,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        if path.parent() != Some(folder) {
            return Err(outside());
        }
        grants.push(ComponentGrant { name, path });
    }
    Ok(grants)
}

/// The component names in a `doc-info` reply of `djvu-read`.
fn component_names(data: &Value) -> Result<Vec<String>, Error> {
    let files = data["value"]["files"]
        .as_array()
        .ok_or_else(|| Error::new("protocol", "a doc-info reply without files"))?;
    Ok(files
        .iter()
        .filter_map(|file| {
            [&file["id"], &file["name"]]
                .into_iter()
                .filter_map(Value::as_str)
                .find(|name| !name.is_empty())
                .map(str::to_owned)
        })
        .collect())
}

/// The next reply that answers a request.
pub fn answer(session: &mut Session, timeout: Duration) -> Result<Reply, Error> {
    match session.next(timeout) {
        None => Err(Error::new("timeout", "no reply from the view process")),
        Some(Ok(Reply::Failed { error, .. }) | Err(error)) => Err(error),
        Some(Ok(reply)) => Ok(reply),
    }
}

fn opened(session: &mut Session, timeout: Duration) -> Result<DjvuDocument, Error> {
    match answer(session, timeout)? {
        Reply::DjvuOpened(document) => Ok(document),
        reply => Err(Error::new(
            "protocol",
            format!("expected an opened DjVu document, got {reply:?}"),
        )),
    }
}

/// A DjVu document open in a view session, with the siblings it may read.
pub struct Opened {
    pub session: Session,
    pub document: DjvuDocument,
    pub grants: Vec<ComponentGrant>,
    /// Normalized read-only outline entries (SB-B3); `None` when reading or normalizing failed.
    pub outline: Option<Vec<Value>>,
}

const OUTLINE_MAX_DEPTH: usize = 64;
const OUTLINE_MAX_NODES: usize = 100_000;
const OUTLINE_MAX_TITLE_UTF16: usize = 16_000_000;

/// Resolves a DjVu outline URL (`#<component-id>` or `#<1-based-page>`) to a 0-based page index,
/// matching Stable's `resolveDjvuOutlineUrlToPageIndex`.
pub fn resolve_outline_url(
    url: &str,
    page_components: Option<&serde_json::Map<String, Value>>,
    page_count: Option<u32>,
) -> Option<u32> {
    let target = url.strip_prefix('#')?;
    if target.is_empty() {
        return None;
    }
    if let Some(index) = page_components
        .and_then(|map| map.get(target))
        .and_then(Value::as_u64)
        && index <= u64::from(u32::MAX)
    {
        let page = index as u32;
        if page_count.is_none_or(|count| page < count) {
            return Some(page);
        }
        return None;
    }
    if target.bytes().all(|b| b.is_ascii_digit())
        && let Ok(page_num) = target.parse::<u64>()
        && page_num >= 1
        && page_num <= u64::from(u32::MAX)
        && page_count.is_none_or(|count| page_num <= u64::from(count))
    {
        return Some((page_num - 1) as u32);
    }
    None
}

/// Normalizes an engine `{"op": "outline"}` reply value into bounded bookmark entries
/// matching Stable's `normalizeDjvuOutlineTree`.
pub fn normalize_outline(value: &Value, page_count: Option<u32>) -> Result<Vec<Value>, Error> {
    let Some(raw) = value["raw"].as_array() else {
        return Ok(Vec::new());
    };
    let page_components = value["pageComponents"].as_object();
    let mut node_count = 0usize;
    let mut total_utf16 = 0usize;

    fn visit(
        nodes: &[Value],
        depth: usize,
        page_components: Option<&serde_json::Map<String, Value>>,
        page_count: Option<u32>,
        node_count: &mut usize,
        total_utf16: &mut usize,
    ) -> Result<Vec<Value>, Error> {
        if depth > OUTLINE_MAX_DEPTH {
            return Err(Error::new(
                "outline",
                format!("DjVu outline nesting is capped at {OUTLINE_MAX_DEPTH}"),
            ));
        }
        let mut out = Vec::with_capacity(nodes.len());
        for node in nodes {
            *node_count += 1;
            if *node_count > OUTLINE_MAX_NODES {
                return Err(Error::new(
                    "outline",
                    "DjVu outline node count exceeds the supported limit",
                ));
            }
            let title = node["title"].as_str().unwrap_or_default();
            *total_utf16 += title.encode_utf16().count();
            if *total_utf16 > OUTLINE_MAX_TITLE_UTF16 {
                return Err(Error::new(
                    "outline",
                    "DjVu outline text exceeds the supported limit",
                ));
            }
            let url = node["url"].as_str().unwrap_or_default();
            let page_index = resolve_outline_url(url, page_components, page_count);
            let children = match node["children"].as_array() {
                Some(kids) if !kids.is_empty() => visit(
                    kids,
                    depth + 1,
                    page_components,
                    page_count,
                    node_count,
                    total_utf16,
                )?,
                _ => Vec::new(),
            };
            out.push(json!({
                "title": title,
                "pageIndex": page_index,
                "namedDest": null,
                "bold": false,
                "italic": false,
                "color": null,
                "items": children,
            }));
        }
        Ok(out)
    }

    visit(
        raw,
        1,
        page_components,
        page_count,
        &mut node_count,
        &mut total_utf16,
    )
}

fn read_outline(session: &mut Session, page_count: u32, timeout: Duration) -> Option<Vec<Value>> {
    if session.read_djvu(0, json!({"op": "outline"})).is_err() {
        return None;
    }
    let Ok(Reply::Data {
        data: Some(data), ..
    }) = answer(session, timeout)
    else {
        return None;
    };
    normalize_outline(&data["value"], Some(page_count)).ok()
}

/// Opens a DjVu document. An indirect one is opened again with grants for
/// the siblings its index names.
pub fn open(path: PathBuf, revision: String, timeout: Duration) -> Result<Opened, Error> {
    let mut session = Session::open(path.clone(), revision)?;
    let document = opened(&mut session, timeout)?;
    if document.doc_type != "indirect" {
        let outline = read_outline(&mut session, document.page_count, timeout);
        return Ok(Opened {
            session,
            document,
            grants: Vec::new(),
            outline,
        });
    }
    session.read_djvu(0, json!({"op": "doc-info"}))?;
    let Reply::Data {
        data: Some(data), ..
    } = answer(&mut session, timeout)?
    else {
        return Err(Error::new("protocol", "expected DjVu doc-info"));
    };
    let grants = grants(&path, component_names(&data)?)?;
    session.grant(grants.clone())?;
    let document = opened(&mut session, timeout)?;
    let outline = read_outline(&mut session, document.page_count, timeout);
    Ok(Opened {
        session,
        document,
        grants,
        outline,
    })
}

/// Check the same index and component identities the reader opened.
pub(crate) fn recheck(grant: &Grant, components: &[(ComponentGrant, String)]) -> Result<(), Error> {
    grant.recheck()?;
    for (component, expected) in components {
        let current = crate::store::witness::path_fact(&component.path)?;
        if current.as_deref() != Some(expected.as_str()) {
            return Err(Error::new(
                "stale-revision",
                format!(
                    "The DjVu component {} changed. Reopen the document before continuing.",
                    component.name
                ),
            ));
        }
    }
    Ok(())
}

/// Start an independent reader of this open revision without discovering new siblings.
pub(crate) fn reopen(
    grant: &Grant,
    revision: &str,
    components: &[(ComponentGrant, String)],
    timeout: Duration,
) -> Result<(Session, DjvuDocument), Error> {
    recheck(grant, components)?;
    let mut session = Session::open_with_components(
        grant.path.clone(),
        revision.to_owned(),
        components
            .iter()
            .map(|(component, _)| component.clone())
            .collect(),
    )?;
    let document = opened(&mut session, timeout)?;
    recheck(grant, components)?;
    Ok((session, document))
}

fn inspect(
    path: &Path,
    revision: String,
    stopped: &dyn Fn() -> bool,
) -> Result<(u32, Vec<ComponentGrant>), Option<Error>> {
    let mut session = Session::open(path.to_owned(), revision)?;
    let wait = |session: &mut Session| loop {
        if stopped() {
            return Err(None);
        }
        match session.next(Duration::from_millis(50)) {
            None => {}
            Some(Ok(Reply::Failed { error, .. }) | Err(error)) => return Err(Some(error)),
            Some(Ok(reply)) => return Ok(reply),
        }
    };
    let Reply::DjvuOpened(document) = wait(&mut session)? else {
        return Err(Some(Error::new(
            "protocol",
            "expected an opened DjVu document",
        )));
    };
    if document.doc_type != "indirect" {
        return Ok((document.page_count, Vec::new()));
    }
    session.read_djvu(0, json!({"op": "doc-info"}))?;
    let Reply::Data {
        data: Some(data), ..
    } = wait(&mut session)?
    else {
        return Err(Some(Error::new("protocol", "expected DjVu doc-info")));
    };
    Ok((document.page_count, grants(path, component_names(&data)?)?))
}

/// The siblings `path`'s index names, none for a document of one file. A large index takes the
/// engine as long as it takes: only `stopped` ends the wait, with `None`.
pub fn components(
    path: &Path,
    revision: String,
    stopped: &dyn Fn() -> bool,
) -> Result<Vec<ComponentGrant>, Option<Error>> {
    inspect(path, revision, stopped).map(|(_, grants)| grants)
}

/// Validates a DjVu file through the engine and returns its page count. `None` once `stopped`.
pub fn probe(
    path: &Path,
    revision: String,
    stopped: &dyn Fn() -> bool,
) -> Result<u32, Option<Error>> {
    let (pages, _) = inspect(path, revision, stopped)?;
    if pages == 0 {
        return Err(Some(Error::new("no-pages", "This DjVu has no pages")));
    }
    Ok(pages)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "evb-viewer-next-djvu-{name}-{}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn file(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, b"AT&TFORM").unwrap();
            path
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn grants_present_siblings_in_index_order() {
        let folder = Folder::new("grants");
        let index = folder.file("index.djvu");
        let high = folder.file("high-dpi.djvu");
        let low = folder.file("low-dpi.djvu");
        let granted = grants(
            &index,
            names(&["low-dpi.djvu", "high-dpi.djvu", "low-dpi.djvu", "gone.djvu"]),
        )
        .unwrap();
        let expected =
            [("low-dpi.djvu", low), ("high-dpi.djvu", high)].map(|(name, path)| ComponentGrant {
                name: name.into(),
                path: fs::canonicalize(path).unwrap(),
            });
        assert_eq!(granted, expected);
    }

    #[test]
    fn refuses_a_component_outside_the_folder() {
        let folder = Folder::new("outside");
        let index = folder.file("index.djvu");
        for name in [
            "../index.djvu",
            "sub/page.djvu",
            "sub\\page.djvu",
            "..",
            ".",
            "",
        ] {
            let error = grants(&index, names(&[name])).unwrap_err();
            assert_eq!(error.code, "component", "{name:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_link_that_leaves_the_folder() {
        let folder = Folder::new("link");
        let other = Folder::new("link-target");
        let index = folder.file("index.djvu");
        let target = other.file("page.djvu");
        std::os::unix::fs::symlink(target, folder.0.join("page.djvu")).unwrap();
        let error = grants(&index, names(&["page.djvu"])).unwrap_err();
        assert_eq!(error.code, "component");
    }

    #[test]
    fn reads_component_names_from_doc_info() {
        let data = json!({"op": "doc-info", "value": {"files": [
            {"id": "p1.djvu", "name": "x"}, {"id": "", "name": "p2.djvu"}, {"id": ""},
        ]}});
        assert_eq!(
            component_names(&data).unwrap(),
            names(&["p1.djvu", "p2.djvu"])
        );
        assert!(component_names(&json!({})).is_err());
    }

    #[test]
    fn opens_djvu_by_name() {
        assert!(is_djvu(Path::new("a/Book.DJVU")));
        assert!(is_djvu(Path::new("b.djv")));
        assert!(is_djvu(Path::new("edge.djvu\u{a0}")));
        assert!(is_djvu(Path::new("c.DjV   ")));
        assert!(!is_djvu(Path::new("book.djvu .pdf")));
        assert!(!is_djvu(Path::new("c.pdf")));
        assert!(!is_djvu(Path::new("djvu")));
    }

    #[test]
    fn normalizes_djvu_outline_component_ids_decimals_and_caps() {
        let value = json!({
            "raw": [
                {"title": "Глава café 📖", "url": "#p0002.djvu", "children": [
                    {"title": "Sub", "url": "#1", "children": []}
                ]},
                {"title": "Out of range", "url": "#99", "children": []},
                {"title": "Malformed", "url": "#+1", "children": []},
                {"title": "Past end component", "url": "#past.djvu", "children": []}
            ],
            "pageComponents": {
                "p0002.djvu": 1,
                "past.djvu": 3
            }
        });
        let normalized = normalize_outline(&value, Some(3)).unwrap();
        assert_eq!(normalized.len(), 4);
        assert_eq!(normalized[0]["title"], "Глава café 📖");
        assert_eq!(normalized[0]["pageIndex"], 1);
        assert_eq!(normalized[0]["items"][0]["pageIndex"], 0);
        assert!(normalized[1]["pageIndex"].is_null());
        assert!(normalized[2]["pageIndex"].is_null());
        assert!(normalized[3]["pageIndex"].is_null());

        for bad in ["#+1", "#12tail", "#0", "#", "x2"] {
            assert_eq!(resolve_outline_url(bad, None, Some(10)), None, "{bad}");
        }
        assert_eq!(resolve_outline_url("#10", None, Some(10)), Some(9));

        // Depth 64 succeeds, depth 65 fails.
        let mut node = json!({"title": "Leaf", "url": "#1", "children": []});
        for depth in 1..OUTLINE_MAX_DEPTH {
            node = json!({"title": format!("L{depth}"), "url": "#1", "children": [node]});
        }
        assert!(normalize_outline(&json!({"raw": [node]}), Some(2)).is_ok());
        let too_deep = json!({"title": "Root", "url": "#1", "children": [node]});
        assert!(normalize_outline(&json!({"raw": [too_deep]}), Some(2)).is_err());

        // 12,000 nodes succeed (above the old 10,000 cap); 100,001 nodes are rejected.
        let large: Vec<Value> = (0..12_000)
            .map(|i| json!({"title": format!("Entry {i}"), "url": "#1", "children": []}))
            .collect();
        let normalized = normalize_outline(&json!({"raw": large}), Some(2)).unwrap();
        assert_eq!(normalized.len(), 12_000);

        let hostile: Vec<Value> = (0..=OUTLINE_MAX_NODES)
            .map(|_| json!({"title": "x", "url": "#1", "children": []}))
            .collect();
        assert!(normalize_outline(&json!({"raw": hostile}), Some(2)).is_err());
    }
}
