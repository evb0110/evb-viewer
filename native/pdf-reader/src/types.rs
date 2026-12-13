use crate::content_parse::{scan_content_tokens, ContentToken, ContentTokenKind};
use crate::page_geometry::{number_object, object_to_f64};
use crate::page_locator::LocatedPages;
use crate::pdf_source::RealSpellings;
use evb_pdf_wasm_support::bounded_io::deserialize_json_slice;
pub use evb_pdf_wasm_support::pdf_catalog::{
    deserialize_bounded_bookmark_items, is_implicit_default_page_labels,
    normalize_bookmark_entries, normalize_page_label_range, normalize_page_label_ranges,
    BookmarkActionTag, BookmarkActionValue, BookmarkDestinationKind, BookmarkEntry,
    BookmarkOriginalDestination, BookmarkSourceTarget, PageLabelRange, MAX_BOOKMARK_ACTION_SIZE,
    MAX_BOOKMARK_DEPTH, MAX_BOOKMARK_ITEMS,
};
use evb_pdf_wasm_support::{NativeError, NativeErrorCode};
use lopdf::{Dictionary, Document, Object, ObjectId, StringFormat};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::error::Error;
use std::ops::Range;

pub const MAX_SIDECAR_BYTES: usize = 256 * 1024 * 1024;
pub const MAX_COLLECTION_ITEMS: usize = 100_000;
pub const MAX_AGGREGATE_TEXT_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_DEFAULT_APPEARANCE_BYTES: usize = 64 * 1024;

pub const ANNOTATION_FLAG_INVISIBLE: i64 = 1;
pub const ANNOTATION_FLAG_HIDDEN: i64 = 2;
pub const ANNOTATION_FLAG_PRINT: i64 = 4;
pub const ANNOTATION_FLAG_NO_ROTATE: i64 = 16;
pub const ANNOTATION_FLAG_NO_VIEW: i64 = 32;

/// The byte-input twin of `read_json_sidecar`: parses a bounded JSON sidecar
/// under `MAX_SIDECAR_BYTES` and the standard error class.
pub fn parse_json_sidecar_bytes<T: DeserializeOwned>(bytes: &[u8], label: &str) -> Result<T> {
    if bytes.len() > MAX_SIDECAR_BYTES {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            format!("{label} exceed the {MAX_SIDECAR_BYTES}-byte admission ceiling"),
        ));
    }
    Ok(deserialize_json_slice(bytes, label)?)
}

pub fn deserialize_collection<'de, D, T>(deserializer: D) -> std::result::Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    evb_pdf_wasm_support::bounded_io::deserialize_bounded_vec::<D, T, MAX_COLLECTION_ITEMS>(
        deserializer,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MarkerRect {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
}

pub fn validate_marker_rect(rect: MarkerRect) -> Result<()> {
    if !rect.left.is_finite()
        || !rect.top.is_finite()
        || !rect.width.is_finite()
        || !rect.height.is_finite()
        || rect.left < 0.0
        || rect.top < 0.0
        || rect.width <= 0.0
        || rect.height <= 0.0
        || rect.left + rect.width > 1.0
        || rect.top + rect.height > 1.0
    {
        return Err("Invalid FreeText note marker rectangle".into());
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PageTreeWalkMode {
    Strict,
    Enumerate,
}

/// Single bounded page-tree walk shared by `PageTreeResolver::validated`
/// (`Strict`) and `PageTreeResolver::for_each_page_id_with_count` (`Enumerate`).
pub fn walk_page_tree<F>(
    document: &impl PdfObjectSource,
    root_pages_id: ObjectId,
    mode: PageTreeWalkMode,
    mut visit: F,
) -> Result<u64>
where
    F: FnMut(ObjectId) -> Result<()>,
{
    walk_page_tree_with_ancestors(document, root_pages_id, mode, |page_id, _| visit(page_id))
}

/// Same bounded page-tree walk as `walk_page_tree`, passing each leaf page its
/// root-to-parent `/Kids` ancestor chain so inheritable attributes resolve in
/// one pass without consulting `/Parent`.
pub fn walk_page_tree_with_ancestors<F>(
    document: &impl PdfObjectSource,
    root_pages_id: ObjectId,
    mode: PageTreeWalkMode,
    mut visit: F,
) -> Result<u64>
where
    F: FnMut(ObjectId, &[ObjectId]) -> Result<()>,
{
    let mut in_path = HashSet::new();
    let mut visited = HashSet::new();
    let mut ancestors = Vec::new();
    walk_page_tree_node(
        document,
        root_pages_id,
        mode,
        &mut in_path,
        &mut visited,
        &mut ancestors,
        0,
        &mut visit,
    )
}

#[allow(clippy::too_many_arguments)]
fn walk_page_tree_node<F>(
    document: &impl PdfObjectSource,
    node_id: ObjectId,
    mode: PageTreeWalkMode,
    in_path: &mut HashSet<ObjectId>,
    visited: &mut HashSet<ObjectId>,
    ancestors: &mut Vec<ObjectId>,
    depth: usize,
    visit: &mut F,
) -> Result<u64>
where
    F: FnMut(ObjectId, &[ObjectId]) -> Result<()>,
{
    if depth >= PAGE_TREE_DEPTH_LIMIT {
        return Err("PDF page tree exceeded the structural depth limit".into());
    }
    if !in_path.insert(node_id) {
        return Err("PDF page tree contains a reference cycle".into());
    }
    if !visited.insert(node_id) {
        in_path.remove(&node_id);
        return Err("PDF page tree shares a node across multiple branches".into());
    }

    let dictionary = page_tree_dictionary(document, node_id)?;
    let result = match page_tree_node_kind(dictionary)? {
        PageTreeNodeKind::Page => {
            visit(node_id, ancestors)?;
            Ok(1)
        }
        PageTreeNodeKind::Pages => {
            let kids = page_tree_kids(document, dictionary)?;
            let strict_declared = match mode {
                PageTreeWalkMode::Strict => Some(page_tree_count(document, dictionary)?),
                PageTreeWalkMode::Enumerate => None,
            };
            let flat_candidate = strict_declared
                .is_some_and(|declared| declared == u64::try_from(kids.len()).unwrap_or(u64::MAX));
            ancestors.push(node_id);
            let mut actual_count = 0_u64;
            let mut kids_result = Ok(());
            for (kid_index, kid) in kids.iter().enumerate() {
                let kid_id = match page_tree_child_id(kid) {
                    Ok(kid_id) => kid_id,
                    Err(error) => {
                        kids_result = Err(error);
                        break;
                    }
                };
                let running_before = actual_count;
                let kid_count = match walk_page_tree_node(
                    document,
                    kid_id,
                    mode,
                    in_path,
                    visited,
                    ancestors,
                    depth + 1,
                    visit,
                ) {
                    Ok(kid_count) => kid_count,
                    Err(error) => {
                        kids_result = Err(error);
                        break;
                    }
                };
                if flat_candidate && kid_count == 1 && running_before != kid_index as u64 {
                    kids_result = Err(format!(
                        "its counts place another page at {}",
                        running_before + 1
                    )
                    .into());
                    break;
                }
                match actual_count.checked_add(kid_count) {
                    Some(next) => actual_count = next,
                    None => {
                        kids_result = Err("PDF page tree page count overflow".into());
                        break;
                    }
                }
            }
            ancestors.pop();
            kids_result.and_then(|()| {
                if let Some(declared_count) = strict_declared {
                    if actual_count != declared_count {
                        return Err(format!(
                            "PDF page tree node {} {} R declared {declared_count} pages but contains {actual_count}",
                            node_id.0, node_id.1
                        )
                        .into());
                    }
                }
                Ok(actual_count)
            })
        }
    };
    in_path.remove(&node_id);
    result
}

pub trait RawStreamSource {
    fn raw_stream(&self, object_id: ObjectId, max_bytes: usize) -> Result<Vec<u8>>;
}

pub type StructuralSource<'a> = &'a dyn RawStreamSource;

pub fn is_unread_base_stream(document: &impl PdfObjectSource, stream: &lopdf::Stream) -> bool {
    stream.content.is_empty()
        && stream.start_position == Some(0)
        && stream
            .dict
            .get(b"Length")
            .ok()
            .and_then(|length| document.resolved(length).ok())
            .and_then(|length| length.as_i64().ok())
            != Some(0)
}

pub type Result<T> = std::result::Result<T, Box<dyn Error>>;

pub fn domain_error(code: NativeErrorCode, message: impl Into<String>) -> Box<dyn Error> {
    Box::new(NativeError::new(code, message))
}

pub fn reclassify_domain_error(
    error: Box<dyn Error>,
    fallback_code: NativeErrorCode,
) -> Box<dyn Error> {
    if error.downcast_ref::<NativeError>().is_some() {
        error
    } else {
        domain_error(fallback_code, error.to_string())
    }
}

#[derive(Clone, Copy)]
pub struct PdfRect {
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
}

impl PdfRect {
    pub fn width(self) -> f64 {
        self.x2 - self.x1
    }

    pub fn height(self) -> f64 {
        self.y2 - self.y1
    }
}

pub const PDF_REFERENCE_LIMIT: usize = 128;
pub const PAGE_TREE_DEPTH_LIMIT: usize = 256;

#[cfg(not(target_family = "wasm"))]
thread_local! {
    static PAGE_TREE_NODE_READ_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(not(target_family = "wasm"))]
pub fn reset_page_tree_node_read_count() {
    PAGE_TREE_NODE_READ_COUNT.with(|count| count.set(0));
}

#[cfg(not(target_family = "wasm"))]
pub fn page_tree_node_read_count() -> usize {
    PAGE_TREE_NODE_READ_COUNT.with(std::cell::Cell::get)
}

/// A page tree that does not resolve is refused, not repaired: a repair
/// would pick one numbering, so the refusal is not `CorruptXref`.
pub fn page_tree_damaged(error: Box<dyn Error>) -> Box<dyn Error> {
    domain_error(
        NativeErrorCode::InvalidRequest,
        format!("The page tree is damaged: {error}"),
    )
}

#[derive(Clone, Debug)]
pub struct PageTreeResolver {
    root_pages_id: ObjectId,
    page_count: u32,
    validated_pages: Option<Vec<ObjectId>>,
    child_prefixes: std::cell::RefCell<HashMap<ObjectId, PageTreePrefixCache>>,
}

#[derive(Clone, Debug, Default)]
struct PageTreePrefixCache {
    /// Cumulative exclusive leaf count and child id for each scanned kid.
    entries: Vec<(u64, ObjectId)>,
    /// Next unscanned index in the node's `/Kids` array.
    next_kid: usize,
    /// True when `declared_count != kids.len()` so direct indexing never applies
    /// and cached prefix lookups can bypass reading the node dictionary again.
    skip_direct_index: bool,
}

impl PageTreeResolver {
    pub fn new(document: &impl PdfObjectSource) -> Result<Self> {
        let catalog = document.dictionary(document.root_id()?)?;
        let root_pages_id = catalog
            .get(b"Pages")?
            .as_reference()
            .map_err(|_| "PDF catalog /Pages must be an indirect reference")?;
        let root_pages = page_tree_dictionary(document, root_pages_id)?;
        if page_tree_node_kind(root_pages)? != PageTreeNodeKind::Pages {
            return Err("PDF catalog /Pages must reference a /Pages node".into());
        }
        let page_count = page_tree_count(document, root_pages)?;
        let page_count = u32::try_from(page_count)
            .map_err(|_| "PDF page count exceeds the supported integer range")?;
        Ok(Self {
            root_pages_id,
            page_count,
            validated_pages: None,
            child_prefixes: std::cell::RefCell::new(HashMap::new()),
        })
    }

    /// The resolver every page edit numbers pages through. It refuses a tree
    /// whose pages a reader could number differently: every leaf is a page,
    /// appears once, has no cycles or shared branches, and every subtree's
    /// declared `/Count` matches its actual leaf count — checked in one O(P) walk.
    pub fn validated(document: &impl PdfObjectSource) -> Result<Self> {
        let tree = Self::new(document).map_err(page_tree_damaged)?;
        let mut pages =
            Vec::with_capacity(usize::try_from(tree.page_count).unwrap_or(0).min(16_384));
        walk_page_tree(
            document,
            tree.root_pages_id,
            PageTreeWalkMode::Strict,
            |id| {
                pages.push(id);
                Ok(())
            },
        )
        .map_err(page_tree_damaged)?;
        Ok(Self {
            validated_pages: Some(pages),
            ..tree
        })
    }

    /// The resolver once both ends of the declared tree resolve, checked
    /// without iterating every leaf. This catches a stale /Count or an
    /// unreachable branch while keeping path-backed admission independent of
    /// document page count.
    pub fn with_both_ends(document: &impl PdfObjectSource) -> Result<Self> {
        let tree = Self::new(document)?;
        for page_number in [1, tree.page_count].into_iter().filter(|page| *page > 0) {
            tree.page_id(document, page_number)?;
        }
        Ok(tree)
    }

    pub fn page_count(&self) -> u32 {
        self.page_count
    }

    pub fn validated_pages(&self) -> Option<&[ObjectId]> {
        self.validated_pages.as_deref()
    }

    pub fn page_id(&self, document: &impl PdfObjectSource, page_number: u32) -> Result<ObjectId> {
        if page_number == 0 || page_number > self.page_count {
            return Err(page_range_error(page_number, self.page_count));
        }
        if let Some(pages) = &self.validated_pages {
            return pages
                .get((page_number - 1) as usize)
                .copied()
                .ok_or_else(|| page_range_error(page_number, self.page_count));
        }
        let mut seen = HashSet::new();
        resolve_page_tree_id(
            document,
            self.root_pages_id,
            u64::from(page_number - 1),
            &mut seen,
            0,
            &self.child_prefixes,
            None,
        )
    }

    pub fn page_id_with_ancestors(
        &self,
        document: &impl PdfObjectSource,
        page_number: u32,
    ) -> Result<(ObjectId, Option<Vec<ObjectId>>)> {
        if page_number == 0 || page_number > self.page_count {
            return Err(page_range_error(page_number, self.page_count));
        }
        if let Some(pages) = &self.validated_pages {
            let page_id = pages
                .get((page_number - 1) as usize)
                .copied()
                .ok_or_else(|| page_range_error(page_number, self.page_count))?;
            return Ok((page_id, None));
        }
        let mut seen = HashSet::new();
        let mut ancestors = Vec::new();
        let page_id = resolve_page_tree_id(
            document,
            self.root_pages_id,
            u64::from(page_number - 1),
            &mut seen,
            0,
            &self.child_prefixes,
            Some(&mut ancestors),
        )?;
        Ok((page_id, Some(ancestors)))
    }

    /// Visit every leaf page without retaining a page-number-to-object map.
    /// Callers should use this only for checks whose result depends on every
    /// page, such as proving that a deleted annotation is no longer referenced.
    pub fn for_each_page_id<F>(&self, document: &impl PdfObjectSource, visit: F) -> Result<()>
    where
        F: FnMut(ObjectId) -> Result<()>,
    {
        self.for_each_page_id_with_count(document, visit)
            .map(|_| ())
    }

    /// Visit every leaf page and return the number of reachable leaves.
    ///
    /// Visits every reachable page leaf in tree order and verifies the total
    /// matches the root `/Count` declaration.
    ///
    /// Tracks both the active structural path (`in_path`, for reference cycles)
    /// and every node visited across the whole traversal (`visited`, rejecting
    /// shared `/Kids` DAG nodes on the first duplicate edge per ISO 32000-1
    /// section 7.7.3). A mismatch fails before the caller can publish its
    /// output.
    pub fn for_each_page_id_with_count<F>(
        &self,
        document: &impl PdfObjectSource,
        mut visit: F,
    ) -> Result<u64>
    where
        F: FnMut(ObjectId) -> Result<()>,
    {
        self.for_each_page_id_with_ancestors_and_count(document, |page_id, _| visit(page_id))
    }

    /// Visit every leaf page along with its root-to-parent `/Kids` ancestor
    /// chain and return the number of reachable leaves.
    pub fn for_each_page_id_with_ancestors_and_count<F>(
        &self,
        document: &impl PdfObjectSource,
        visit: F,
    ) -> Result<u64>
    where
        F: FnMut(ObjectId, &[ObjectId]) -> Result<()>,
    {
        let count = walk_page_tree_with_ancestors(
            document,
            self.root_pages_id,
            PageTreeWalkMode::Enumerate,
            visit,
        )?;
        if count != u64::from(self.page_count) {
            return Err(format!(
                "PDF page tree declared {} pages but contains {count}",
                self.page_count
            )
            .into());
        }
        Ok(count)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PageTreeNodeKind {
    Page,
    Pages,
}

pub fn page_tree_node_kind(dictionary: &Dictionary) -> Result<PageTreeNodeKind> {
    match dictionary.get(b"Type")?.as_name()? {
        b"Page" => Ok(PageTreeNodeKind::Page),
        b"Pages" => Ok(PageTreeNodeKind::Pages),
        type_name => Err(format!(
            "PDF page tree node has unsupported /Type /{}",
            String::from_utf8_lossy(type_name)
        )
        .into()),
    }
}

pub fn page_tree_count(document: &impl PdfObjectSource, dictionary: &Dictionary) -> Result<u64> {
    let count = document.resolved(dictionary.get(b"Count")?)?.as_i64()?;
    if count < 0 {
        return Err("PDF page tree /Count must not be negative".into());
    }
    u64::try_from(count).map_err(|_| "PDF page tree /Count is invalid".into())
}

pub fn page_tree_dictionary(
    document: &impl PdfObjectSource,
    node_id: ObjectId,
) -> Result<&Dictionary> {
    let dictionary = document.dictionary(node_id)?;
    #[cfg(test)]
    if dictionary
        .get(b"Type")
        .ok()
        .and_then(|object| object.as_name().ok())
        .is_some_and(|name| name == b"Page" || name == b"Pages")
    {
        PAGE_TREE_NODE_READ_COUNT.with(|count| count.set(count.get().saturating_add(1)));
    }
    Ok(dictionary)
}

pub fn page_tree_kids<'a>(
    document: &'a impl PdfObjectSource,
    dictionary: &'a Dictionary,
) -> Result<&'a [Object]> {
    Ok(document
        .resolved(dictionary.get(b"Kids")?)?
        .as_array()?
        .as_slice())
}

pub fn page_tree_child_id(object: &Object) -> Result<ObjectId> {
    object
        .as_reference()
        .map_err(|_| "PDF page tree /Kids must contain indirect references".into())
}

fn page_range_error(page_number: u32, page_count: u32) -> Box<dyn Error> {
    format!("Page {page_number} is outside the document page range 1-{page_count}").into()
}

#[allow(clippy::too_many_arguments)]
fn resolve_page_tree_id(
    document: &impl PdfObjectSource,
    node_id: ObjectId,
    target_page_index: u64,
    seen: &mut HashSet<ObjectId>,
    depth: usize,
    child_prefixes: &std::cell::RefCell<HashMap<ObjectId, PageTreePrefixCache>>,
    mut ancestors: Option<&mut Vec<ObjectId>>,
) -> Result<ObjectId> {
    if depth >= PAGE_TREE_DEPTH_LIMIT {
        return Err("PDF page tree exceeded the structural depth limit".into());
    }
    if !seen.insert(node_id) {
        return Err("PDF page tree contains a reference cycle".into());
    }

    let cached_hit = {
        let prefixes = child_prefixes.borrow();
        prefixes
            .get(&node_id)
            .filter(|cache| cache.skip_direct_index)
            .and_then(|cache| {
                let pos = cache
                    .entries
                    .partition_point(|&(end, _)| end <= target_page_index);
                cache.entries.get(pos).map(|&(_, kid_id)| {
                    let skipped = if pos == 0 {
                        0
                    } else {
                        cache.entries[pos - 1].0
                    };
                    (kid_id, target_page_index - skipped)
                })
            })
    };
    if let Some((kid_id, sub_index)) = cached_hit {
        if let Some(chain) = ancestors.as_deref_mut() {
            chain.push(node_id);
        }
        let result = resolve_page_tree_id(
            document,
            kid_id,
            sub_index,
            seen,
            depth + 1,
            child_prefixes,
            ancestors,
        );
        seen.remove(&node_id);
        return result;
    }

    let dictionary = page_tree_dictionary(document, node_id)?;
    let result = match page_tree_node_kind(dictionary)? {
        PageTreeNodeKind::Page => {
            if target_page_index == 0 {
                Ok(node_id)
            } else {
                Err("PDF page tree did not contain the requested page".into())
            }
        }
        PageTreeNodeKind::Pages => {
            let kids = page_tree_kids(document, dictionary)?;
            let declared_count = page_tree_count(document, dictionary)?;
            let count_matches_kids =
                declared_count == u64::try_from(kids.len()).unwrap_or(u64::MAX);
            // A /Kids array whose length equals /Count has one page per child
            // in a well-formed tree. Check direct indexing before consulting
            // the prefix cache so ordinal resolution never depends on which
            // pages were queried earlier; a non-unit child falls through to
            // the count-aware prefix walk below.
            if count_matches_kids {
                if let Ok(kid_index) = usize::try_from(target_page_index) {
                    if let Some(kid) = kids.get(kid_index) {
                        let kid_id = page_tree_child_id(kid)?;
                        let kid_dictionary = page_tree_dictionary(document, kid_id)?;
                        match page_tree_node_kind(kid_dictionary)? {
                            PageTreeNodeKind::Page => {
                                if let Some(chain) = ancestors.as_deref_mut() {
                                    chain.push(node_id);
                                }
                                seen.remove(&node_id);
                                return Ok(kid_id);
                            }
                            PageTreeNodeKind::Pages
                                if page_tree_count(document, kid_dictionary)? == 1 =>
                            {
                                if let Some(chain) = ancestors.as_deref_mut() {
                                    chain.push(node_id);
                                }
                                let result = resolve_page_tree_id(
                                    document,
                                    kid_id,
                                    0,
                                    seen,
                                    depth + 1,
                                    child_prefixes,
                                    ancestors,
                                );
                                seen.remove(&node_id);
                                return result;
                            }
                            PageTreeNodeKind::Pages => {}
                        }
                    }
                }
            }
            let target_child = {
                let mut prefixes = child_prefixes.borrow_mut();
                let cache = prefixes.entry(node_id).or_default();
                cache.skip_direct_index = !count_matches_kids;
                let pos = cache
                    .entries
                    .partition_point(|&(end, _)| end <= target_page_index);
                if let Some(&(_, kid_id)) = cache.entries.get(pos) {
                    let skipped = if pos == 0 {
                        0
                    } else {
                        cache.entries[pos - 1].0
                    };
                    Some((kid_id, target_page_index - skipped))
                } else {
                    let mut skipped_pages = cache.entries.last().map_or(0, |&(end, _)| end);
                    let mut found = None;
                    while cache.next_kid < kids.len() {
                        let kid = &kids[cache.next_kid];
                        let kid_id = page_tree_child_id(kid)?;
                        let kid_dictionary = page_tree_dictionary(document, kid_id)?;
                        let kid_count = match page_tree_node_kind(kid_dictionary)? {
                            PageTreeNodeKind::Page => 1,
                            PageTreeNodeKind::Pages => page_tree_count(document, kid_dictionary)?,
                        };
                        let end = skipped_pages
                            .checked_add(kid_count)
                            .ok_or("PDF page tree page count overflow")?;
                        cache.entries.push((end, kid_id));
                        cache.next_kid += 1;
                        if target_page_index < end {
                            found = Some((kid_id, target_page_index - skipped_pages));
                            break;
                        }
                        skipped_pages = end;
                    }
                    found
                }
            };
            match target_child {
                Some((kid_id, sub_index)) => {
                    if let Some(chain) = ancestors.as_deref_mut() {
                        chain.push(node_id);
                    }
                    resolve_page_tree_id(
                        document,
                        kid_id,
                        sub_index,
                        seen,
                        depth + 1,
                        child_prefixes,
                        ancestors,
                    )
                }
                None => Err("PDF page tree did not contain the requested page".into()),
            }
        }
    };
    seen.remove(&node_id);
    result
}

pub fn parse_pdf_version_tuple(raw: &str) -> Option<(u32, u32)> {
    let (major, minor) = raw.trim().split_once('.')?;
    if major.is_empty()
        || minor.is_empty()
        || !major.bytes().all(|byte| byte.is_ascii_digit())
        || !minor.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    Some((major.parse().ok()?, minor.parse().ok()?))
}

pub trait PdfObjectSource {
    fn located_pages(&self) -> Option<&LocatedPages> {
        None
    }

    /// Header PDF version string (for example `"1.7"` or `"2.0"`), when known.
    fn header_version(&self) -> Option<&str> {
        None
    }

    fn real_spelling(&self, _id: ObjectId, _path: &[u8], _value: f32) -> Option<&str> {
        None
    }

    fn has_real_spellings(&self) -> bool {
        false
    }

    fn stored_object(&self, object_id: ObjectId) -> Option<&Object>;

    fn page_ids(&self) -> BTreeMap<u32, ObjectId>;

    fn root_id(&self) -> Result<ObjectId>;

    fn resolved<'a>(&'a self, object: &'a Object) -> Result<&'a Object> {
        let mut object = object;
        for _ in 0..PDF_REFERENCE_LIMIT {
            let Ok(object_id) = object.as_reference() else {
                return Ok(object);
            };
            object = self
                .stored_object(object_id)
                .ok_or_else(|| missing_object_message(object_id))?;
        }
        Err("PDF reference chain exceeded the dereference limit".into())
    }

    fn object(&self, object_id: ObjectId) -> Result<&Object> {
        let object = self
            .stored_object(object_id)
            .ok_or_else(|| missing_object_message(object_id))?;
        self.resolved(object)
    }

    fn dictionary(&self, object_id: ObjectId) -> Result<&Dictionary> {
        Ok(self.object(object_id)?.as_dict()?)
    }

    /// Effective PDF version as `max(header_version, catalog /Version)`,
    /// matching ISO 32000-2 §7.7.2.
    fn effective_pdf_version(&self) -> Option<(u32, u32)> {
        let header = self.header_version().and_then(parse_pdf_version_tuple);
        let catalog = self
            .root_id()
            .ok()
            .and_then(|catalog_id| self.dictionary(catalog_id).ok())
            .and_then(|dict| dict.get(b"Version").ok())
            .and_then(|object| self.resolved(object).ok())
            .and_then(|object| object.as_name().ok())
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .and_then(parse_pdf_version_tuple);
        match (header, catalog) {
            (Some(header), Some(catalog)) => Some(header.max(catalog)),
            (Some(header), None) => Some(header),
            (None, Some(catalog)) => Some(catalog),
            (None, None) => None,
        }
    }

    fn requires_pdf_2_0_note_appearance(&self) -> bool {
        self.effective_pdf_version()
            .is_some_and(|version| version >= (2, 0))
    }
}

fn missing_object_message(object_id: ObjectId) -> String {
    format!("Object {}R{} was not found", object_id.0, object_id.1)
}

/// The read seam made writable for one output strategy. A mutation written
/// against it serves both: a loaded document changes in place for a full
/// rewrite, an incremental one copies each written object into the revision
/// it appends. Reads see the writes already made.
pub trait PdfObjectStore: PdfObjectSource {
    fn object_mut(&mut self, object_id: ObjectId) -> Result<&mut Object>;

    /// Drops an object: a loaded document forgets it, an appended revision
    /// frees it as `null` over the base revision that still holds it.
    fn delete_object(&mut self, object_id: ObjectId);

    /// Every object a reader of this state finds, each once.
    fn stored_objects(&self) -> impl Iterator<Item = (ObjectId, &Object)>;

    /// The highest object number in use; new objects are numbered past it.
    fn max_id(&self) -> u32;

    /// Reserves the next object number past `max_id`.
    fn new_object_id(&mut self) -> ObjectId;

    /// Stores `object` as `object_id`: a new number from `new_object_id`, or
    /// one whose whole object it replaces.
    fn put_object(&mut self, object_id: ObjectId, object: Object);

    fn add_object(&mut self, object: impl Into<Object>) -> ObjectId {
        let object_id = self.new_object_id();
        self.put_object(object_id, object.into());
        object_id
    }

    fn dictionary_mut(&mut self, object_id: ObjectId) -> Result<&mut Dictionary> {
        Ok(self.object_mut(object_id)?.as_dict_mut()?)
    }

    fn set_real_spellings(
        &mut self,
        _id: ObjectId,
        _prefix: &[u8],
        _entries: Vec<RealSpellingEntry>,
    ) {
    }
}

impl PdfObjectStore for Document {
    fn object_mut(&mut self, object_id: ObjectId) -> Result<&mut Object> {
        Ok(self.get_object_mut(object_id)?)
    }

    fn delete_object(&mut self, object_id: ObjectId) {
        self.objects.remove(&object_id);
    }

    fn stored_objects(&self) -> impl Iterator<Item = (ObjectId, &Object)> {
        self.objects.iter().map(|(id, object)| (*id, object))
    }

    fn max_id(&self) -> u32 {
        self.max_id
    }

    fn new_object_id(&mut self) -> ObjectId {
        Document::new_object_id(self)
    }

    fn put_object(&mut self, object_id: ObjectId, object: Object) {
        self.max_id = self.max_id.max(object_id.0);
        self.objects.insert(object_id, object);
    }
}

impl PdfObjectSource for Document {
    fn header_version(&self) -> Option<&str> {
        Some(self.version.as_str())
    }

    fn stored_object(&self, object_id: ObjectId) -> Option<&Object> {
        self.objects.get(&object_id)
    }

    fn page_ids(&self) -> BTreeMap<u32, ObjectId> {
        crate::pdf_source::collect_document_pages(self)
    }

    fn root_id(&self) -> Result<ObjectId> {
        Ok(self.trailer.get(b"Root")?.as_reference()?)
    }
}

/// Decodes any PDF text string: UTF-8, UTF-16BE, or UTF-16LE by BOM, otherwise
/// PDFDocEncoding. Strips UTF-8 BOMs and ISO 32000-1 §7.9.2.2 language escape
/// sequences; drops an odd trailing byte and replaces lone surrogates in UTF-16.
/// Callers share this so one string decodes the same everywhere.
pub fn pdf_string_to_text(object: &Object) -> Option<String> {
    let Object::String(bytes, _) = object else {
        return None;
    };
    let decoded = if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        strip_pdf_language_escapes(&String::from_utf8_lossy(rest))
    } else if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        strip_pdf_language_escapes(&decode_pdf_utf16(rest, true))
    } else if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        strip_pdf_language_escapes(&decode_pdf_utf16(rest, false))
    } else {
        lopdf::decode_text_string(object).ok()?
    };
    Some(decoded)
}

fn decode_pdf_utf16(bytes: &[u8], big_endian: bool) -> String {
    let units = bytes.chunks_exact(2).map(|pair| {
        if big_endian {
            u16::from_be_bytes([pair[0], pair[1]])
        } else {
            u16::from_le_bytes([pair[0], pair[1]])
        }
    });
    char::decode_utf16(units)
        .map(|result| result.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

fn strip_pdf_language_escapes(text: &str) -> String {
    if !text.contains('\u{001B}') {
        return text.to_string();
    }
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('\u{001B}') {
        output.push_str(&rest[..start]);
        let after_open = &rest[start + 1..];
        if let Some(end) = after_open.find('\u{001B}') {
            let tag = &after_open[..end];
            let valid_tag = tag.len() >= 2
                && tag.as_bytes()[0].is_ascii_alphabetic()
                && tag.as_bytes()[1].is_ascii_alphabetic()
                && tag
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
            if valid_tag {
                rest = &after_open[end + 1..];
                continue;
            }
        }
        output.push('\u{001B}');
        rest = after_open;
    }
    output.push_str(rest);
    output
}

/// A PDF text string in UTF-16BE, written as hexadecimal.
pub fn text_object(text: &str) -> Object {
    Object::String(encode_pdf_text_string(text), StringFormat::Hexadecimal)
}

pub fn encode_pdf_text_string(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(2 + (text.len() * 2));
    bytes.push(0xFE);
    bytes.push(0xFF);
    for code_unit in text.encode_utf16() {
        bytes.push((code_unit >> 8) as u8);
        bytes.push((code_unit & 0xFF) as u8);
    }
    bytes
}

pub fn rect_object(rect: PdfRect) -> Object {
    Object::Array(vec![
        number_object(rect.x1),
        number_object(rect.y1),
        number_object(rect.x2),
        number_object(rect.y2),
    ])
}

pub fn annotation_related_ref(dict: &Dictionary, key: &[u8]) -> Option<ObjectId> {
    dict.get(key).and_then(Object::as_reference).ok()
}

pub fn annotation_subtype(dict: &Dictionary) -> String {
    dict.get(b"Subtype")
        .and_then(Object::as_name)
        .ok()
        .map(|name| {
            String::from_utf8_lossy(name)
                .chars()
                .filter(|character| character.is_ascii_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect()
        })
        .unwrap_or_default()
}

pub fn format_pdfjs_annotation_ref(object_id: ObjectId) -> String {
    if object_id.1 == 0 {
        format!("{}R", object_id.0)
    } else {
        format!("{}R{}", object_id.0, object_id.1)
    }
}

pub fn normalize_pdfjs_annotation_id(value: &str) -> Option<String> {
    parse_pdfjs_annotation_object_id(value).map(format_pdfjs_annotation_ref)
}

/// Accept PDF.js's compact identity and the canonical reference emitted by
/// the app and native identity-binding reports through the same parser.
pub fn parse_pdfjs_annotation_object_id(value: &str) -> Option<ObjectId> {
    let mut parts = value.trim().split_ascii_whitespace();
    let first = parts.next()?;
    let (object, generation) = match (parts.next(), parts.next(), parts.next()) {
        (Some(generation), Some("R"), None) => (first, generation),
        (None, None, None) => {
            let (object, generation) = first.split_once('R')?;
            (
                object,
                if generation.is_empty() {
                    "0"
                } else {
                    generation
                },
            )
        }
        _ => return None,
    };
    if !object.bytes().all(|byte| byte.is_ascii_digit())
        || !generation.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let object = object.parse::<u32>().ok()?;
    let generation = generation.parse::<u16>().ok()?;
    (object > 0).then_some((object, generation))
}

pub fn normalize_managed_shape_stable_key(value: Option<&str>) -> Option<String> {
    let trimmed = value?.trim();
    (!trimmed.is_empty()).then_some(trimmed.to_string())
}

pub fn read_managed_shape_stable_key(dict: &Dictionary) -> Option<String> {
    dict.get(b"EVBShapeKey")
        .ok()
        .and_then(pdf_string_to_text)
        .and_then(|value| normalize_managed_shape_stable_key(Some(&value)))
}

/// The /F flags of an annotation, read through the document so an indirect
/// reference resolves. A missing or unreadable /F reads as 0.
pub fn annotation_flags(document: &impl PdfObjectSource, annotation: &Dictionary) -> i64 {
    annotation
        .get(b"F")
        .ok()
        .and_then(|flags| document.resolved(flags).ok())
        .and_then(|flags| flags.as_i64().ok())
        .unwrap_or(0)
}

/// The flags advanced print reads. An EVB-owned shape saved before the Print
/// flag was written has no /F at all; it reads as printable, as the next save
/// of it would write the flag. Any other annotation without /F keeps the 0 it
/// always had.
pub fn annotation_print_flags(document: &impl PdfObjectSource, annotation: &Dictionary) -> i64 {
    if annotation.has(b"F") {
        annotation_flags(document, annotation)
    } else if read_managed_shape_stable_key(annotation).is_some() {
        ANNOTATION_FLAG_PRINT
    } else {
        0
    }
}

/// Sets the Print flag on top of `flags`, the annotation's existing flags as
/// `annotation_print_flags` read them, so its other bits survive.
pub fn set_print_flag(dict: &mut Dictionary, flags: i64) {
    dict.set("F", Object::Integer(flags | ANNOTATION_FLAG_PRINT));
}

/// What a DA says, read through the bounded PDF content lexer: the last
/// complete `/Name n Tf` (keeping finite zero distinct from missing or
/// unsupported sizes) and the active stroking/nonstroking device colors.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DefaultAppearance {
    pub font: Option<Vec<u8>>,
    pub size: Option<f64>,
    pub fill: Option<Vec<f64>>,
    pub stroke: Option<Vec<f64>>,
}

impl DefaultAppearance {
    /// The fixed size, where EVB can draw text at it.
    pub fn font_size(&self) -> Option<f64> {
        self.size
            .filter(|v| v.is_finite() && *v > 0.0 && *v <= 512.0)
    }

    /// Whether the last complete `Tf` explicitly declared PDF `0` autosize.
    pub fn is_autosize(&self) -> bool {
        self.size == Some(0.0)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TfSizeSpan {
    pub span: Range<usize>,
    pub numeric: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParsedDefaultAppearance {
    pub da: DefaultAppearance,
    pub tf_size_spans: Vec<TfSizeSpan>,
    pub has_malformed_tf: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeviceColorSpace {
    Gray,
    Rgb,
    Cmyk,
}

impl DeviceColorSpace {
    fn from_name(name: &[u8]) -> Option<Self> {
        match name {
            b"DeviceGray" => Some(Self::Gray),
            b"DeviceRGB" => Some(Self::Rgb),
            b"DeviceCMYK" => Some(Self::Cmyk),
            _ => None,
        }
    }

    fn arity(self) -> usize {
        match self {
            Self::Gray => 1,
            Self::Rgb => 3,
            Self::Cmyk => 4,
        }
    }

    fn initial_color(self) -> Vec<f64> {
        match self {
            Self::Gray => vec![0.0],
            Self::Rgb => vec![0.0, 0.0, 0.0],
            Self::Cmyk => vec![0.0, 0.0, 0.0, 1.0],
        }
    }
}

fn unit_color_operands(operands: &[&ContentToken], arity: usize) -> Option<Vec<f64>> {
    if operands.len() != arity {
        return None;
    }
    operands
        .iter()
        .map(|token| match token.kind {
            ContentTokenKind::Number(value)
                if value.is_finite() && (0.0..=1.0).contains(&value) =>
            {
                Some(value)
            }
            _ => None,
        })
        .collect()
}

pub fn parse_default_appearance_bytes(bytes: &[u8]) -> Option<ParsedDefaultAppearance> {
    let tokens = scan_content_tokens(bytes, MAX_DEFAULT_APPEARANCE_BYTES).ok()?;
    let mut parsed = ParsedDefaultAppearance::default();
    let mut operands: Vec<&ContentToken> = Vec::new();
    let mut nonstroking_space = Some(DeviceColorSpace::Gray);
    let mut stroking_space = Some(DeviceColorSpace::Gray);

    for (index, token) in tokens.iter().enumerate() {
        match &token.kind {
            ContentTokenKind::Name(_)
            | ContentTokenKind::Number(_)
            | ContentTokenKind::OtherObject => {
                operands.push(token);
            }
            ContentTokenKind::StrayDelimiter => {
                operands.clear();
            }
            ContentTokenKind::Operator(op) => {
                match op.as_slice() {
                    b"Tf" => {
                        if let [name_tok, size_tok] = operands.as_slice() {
                            if let (ContentTokenKind::Name(font), ContentTokenKind::Number(size)) =
                                (&name_tok.kind, &size_tok.kind)
                            {
                                parsed.da.font = Some(font.clone());
                                parsed.da.size = Some(*size);
                                parsed.tf_size_spans.push(TfSizeSpan {
                                    span: size_tok.span.clone(),
                                    numeric: Some(*size),
                                });
                            } else {
                                parsed.has_malformed_tf = true;
                            }
                        } else {
                            parsed.has_malformed_tf = true;
                            // Preserve recognizable malformed-size repair (e.g.
                            // `/Helv nope Tf`) for the patcher without giving
                            // the malformed operation valid semantics.
                            if index >= 2
                                && matches!(tokens[index - 2].kind, ContentTokenKind::Name(_))
                                && !matches!(
                                    tokens[index - 1].kind,
                                    ContentTokenKind::Name(_) | ContentTokenKind::StrayDelimiter
                                )
                            {
                                parsed.tf_size_spans.push(TfSizeSpan {
                                    span: tokens[index - 1].span.clone(),
                                    numeric: None,
                                });
                            }
                        }
                    }
                    b"g" => {
                        if let Some(values) = unit_color_operands(&operands, 1) {
                            nonstroking_space = Some(DeviceColorSpace::Gray);
                            parsed.da.fill = Some(values);
                        }
                    }
                    b"rg" => {
                        if let Some(values) = unit_color_operands(&operands, 3) {
                            nonstroking_space = Some(DeviceColorSpace::Rgb);
                            parsed.da.fill = Some(values);
                        }
                    }
                    b"k" => {
                        if let Some(values) = unit_color_operands(&operands, 4) {
                            nonstroking_space = Some(DeviceColorSpace::Cmyk);
                            parsed.da.fill = Some(values);
                        }
                    }
                    b"G" => {
                        if let Some(values) = unit_color_operands(&operands, 1) {
                            stroking_space = Some(DeviceColorSpace::Gray);
                            parsed.da.stroke = Some(values);
                        }
                    }
                    b"RG" => {
                        if let Some(values) = unit_color_operands(&operands, 3) {
                            stroking_space = Some(DeviceColorSpace::Rgb);
                            parsed.da.stroke = Some(values);
                        }
                    }
                    b"K" => {
                        if let Some(values) = unit_color_operands(&operands, 4) {
                            stroking_space = Some(DeviceColorSpace::Cmyk);
                            parsed.da.stroke = Some(values);
                        }
                    }
                    b"cs" => {
                        let space = match operands.as_slice() {
                            [name_tok] => match &name_tok.kind {
                                ContentTokenKind::Name(name) => DeviceColorSpace::from_name(name),
                                _ => None,
                            },
                            _ => None,
                        };
                        nonstroking_space = space;
                        parsed.da.fill = space.map(DeviceColorSpace::initial_color);
                    }
                    b"CS" => {
                        let space = match operands.as_slice() {
                            [name_tok] => match &name_tok.kind {
                                ContentTokenKind::Name(name) => DeviceColorSpace::from_name(name),
                                _ => None,
                            },
                            _ => None,
                        };
                        stroking_space = space;
                        parsed.da.stroke = space.map(DeviceColorSpace::initial_color);
                    }
                    b"sc" | b"scn" => {
                        if let Some(space) = nonstroking_space {
                            if let Some(values) = unit_color_operands(&operands, space.arity()) {
                                parsed.da.fill = Some(values);
                            }
                        }
                    }
                    b"SC" | b"SCN" => {
                        if let Some(space) = stroking_space {
                            if let Some(values) = unit_color_operands(&operands, space.arity()) {
                                parsed.da.stroke = Some(values);
                            }
                        }
                    }
                    _ => {}
                }
                operands.clear();
            }
        }
    }

    Some(parsed)
}

pub fn read_xref_stream_field(entry: &[u8], cursor: &mut usize, width: usize) -> Result<u64> {
    let bytes = entry
        .get(
            *cursor
                ..cursor
                    .checked_add(width)
                    .ok_or("Invalid xref field width")?,
        )
        .ok_or("Native incremental append xref stream field ended early")?;
    *cursor += width;
    bytes.iter().try_fold(0u64, |value, byte| {
        value
            .checked_mul(256)
            .and_then(|value| value.checked_add(u64::from(*byte)))
            .ok_or_else(|| "Native incremental append xref stream field overflow".into())
    })
}

pub fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

pub fn find_last_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .rposition(|window| window == needle)
}

pub fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

pub fn skip_ascii_whitespace(bytes: &[u8], mut index: usize) -> usize {
    while index < bytes.len() && bytes[index].is_ascii_whitespace() {
        index += 1;
    }
    index
}

pub fn skip_stream_line_ending(bytes: &[u8], index: usize) -> usize {
    match bytes.get(index..) {
        Some(bytes) if bytes.starts_with(b"\r\n") => index + 2,
        Some(bytes) if bytes.starts_with(b"\n") || bytes.starts_with(b"\r") => index + 1,
        _ => index,
    }
}

pub fn parse_u64_token(bytes: &[u8], index: usize) -> Option<(u64, usize)> {
    let mut index = skip_ascii_whitespace(bytes, index);
    let start = index;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
    }
    if start == index {
        return None;
    }
    let value = std::str::from_utf8(&bytes[start..index])
        .ok()?
        .parse()
        .ok()?;
    Some((value, index))
}

pub fn parse_u32_token(bytes: &[u8], index: usize) -> Option<(u32, usize)> {
    let (value, index) = parse_u64_token(bytes, index)?;
    Some((u32::try_from(value).ok()?, index))
}

pub fn parse_u16_token(bytes: &[u8], index: usize) -> Option<(u16, usize)> {
    let (value, index) = parse_u64_token(bytes, index)?;
    Some((u16::try_from(value).ok()?, index))
}

pub type RealSpellingEntry = (Box<[u8]>, u32, Box<str>);

pub fn lookup_real_spelling<'a>(
    reals: &'a HashMap<ObjectId, RealSpellings>,
    id: ObjectId,
    path: &[u8],
    value: f32,
) -> Option<&'a str> {
    let (bits, text) = reals.get(&id)?.get(path)?;
    (*bits == value.to_bits()).then_some(&**text)
}

pub fn io_domain_error(error: std::io::Error) -> Box<dyn Error> {
    domain_error(NativeErrorCode::Io, error.to_string())
}

#[derive(Clone, Copy)]
pub struct PdfMatrix {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub e: f64,
    pub f: f64,
}

impl PdfMatrix {
    pub const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    pub fn from_values(values: [f64; 6]) -> Self {
        Self {
            a: values[0],
            b: values[1],
            c: values[2],
            d: values[3],
            e: values[4],
            f: values[5],
        }
    }

    pub fn from_operation(operation: &lopdf::content::Operation) -> Option<Self> {
        let values = operation
            .operands
            .iter()
            .map(|operand| object_to_f64(operand).ok())
            .collect::<Option<Vec<_>>>()?;
        let values: [f64; 6] = values.try_into().ok()?;
        Some(Self::from_values(values))
    }

    pub fn concat(self, rhs: Self) -> Self {
        Self {
            a: self.a * rhs.a + self.c * rhs.b,
            b: self.b * rhs.a + self.d * rhs.b,
            c: self.a * rhs.c + self.c * rhs.d,
            d: self.b * rhs.c + self.d * rhs.d,
            e: self.a * rhs.e + self.c * rhs.f + self.e,
            f: self.b * rhs.e + self.d * rhs.f + self.f,
        }
    }

    pub fn translation(x: f64, y: f64) -> Self {
        Self {
            e: x,
            f: y,
            ..Self::IDENTITY
        }
    }

    pub fn transform(self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }

    pub fn operands(self) -> Vec<Object> {
        [self.a, self.b, self.c, self.d, self.e, self.f]
            .into_iter()
            .map(number_object)
            .collect()
    }

    pub fn local_horizontal_offset(self, line: Self) -> Option<f64> {
        let determinant = line.a * line.d - line.b * line.c;
        if determinant.abs() <= f64::EPSILON {
            return None;
        }
        let delta_x = self.e - line.e;
        let delta_y = self.f - line.f;
        Some((delta_x * line.d - line.c * delta_y) / determinant)
    }

    pub fn bounds(self, rect: PdfRect) -> PdfRect {
        let points = [
            (rect.x1, rect.y1),
            (rect.x1, rect.y2),
            (rect.x2, rect.y1),
            (rect.x2, rect.y2),
        ]
        .map(|(x, y)| self.transform(x, y));
        PdfRect {
            x1: points.iter().map(|p| p.0).fold(f64::INFINITY, f64::min),
            y1: points.iter().map(|p| p.1).fold(f64::INFINITY, f64::min),
            x2: points.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max),
            y2: points.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max),
        }
    }
}

pub fn digest_hex(digest: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(digest.len() * 2);
    for byte in digest {
        output.push(char::from(HEX[usize::from(byte >> 4)]));
        output.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    output
}

pub fn resolved_dictionary<'a>(
    document: &'a Document,
    object: &'a Object,
) -> Option<&'a Dictionary> {
    document.resolved(object).ok()?.as_dict().ok()
}
