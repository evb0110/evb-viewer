use super::*;
use crate::catalog::{CatalogWalkState, CATALOG_WALK_DEPTH_LIMIT};
use evb_native_support::pdf_catalog::BookmarkOriginalDestination;
use evb_pdf_reader::outline::names::named_dest_object;
#[cfg(test)]
pub(crate) use evb_pdf_reader::outline::read_pdf_outline;
pub(crate) use evb_pdf_reader::outline::{
    actions::{bookmark_action_object, bookmark_name_object},
    collect_catalog_page_indices, names, normalize_bookmark_entries,
};
use lopdf::dictionary;

fn validate_bookmark_source_references(
    document: &impl PdfObjectSource,
    items: &[BookmarkEntry],
) -> Result<()> {
    fn collect(items: &[BookmarkEntry], references: &mut HashSet<ObjectId>) {
        for item in items {
            if item.page_index.is_none() && item.named_dest.is_none() {
                if let Some(BookmarkOriginalDestination {
                    source_target: BookmarkSourceTarget::Reference { num, gen },
                    ..
                }) = &item.original_destination
                {
                    references.insert((*num, *gen));
                }
            }
            collect(&item.items, references);
        }
    }
    let mut references = HashSet::new();
    collect(items, &mut references);
    if collect_catalog_page_indices(document, &references)?.len() != references.len() {
        return Err("Original bookmark destination is not in the current page tree".into());
    }
    Ok(())
}

fn source_bookmark_destination(
    document: &impl PdfObjectSource,
    page_resolver: &PageLookup<'_>,
    item: &BookmarkEntry,
) -> Result<Option<Object>> {
    use evb_native_support::pdf_catalog::BookmarkSourceTarget;
    if let Some(name) = item.named_dest.as_deref() {
        let destination = named_dest_object(name, item.original_named_dest.as_ref());
        // ISO 32000 12.3.2.3: a string resolves through /Names /Dests and a
        // name through catalog /Dests, so a legacy-only name is written as one.
        if matches!(destination, Object::String(..)) && is_legacy_dests_only(document, name)? {
            return Ok(Some(Object::Name(name.as_bytes().to_vec())));
        }
        return Ok(Some(destination));
    }
    let Some(original) = &item.original_destination else {
        return Ok(None);
    };
    let page_id = match (item.page_index, &original.source_target) {
        (None, BookmarkSourceTarget::Reference { num, gen }) => (*num, *gen),
        (Some(index), _) | (None, &BookmarkSourceTarget::PageIndex(index)) => page_resolver
            .page_id(
                document,
                index.checked_add(1).ok_or("Invalid bookmark page index")?,
            )?,
    };
    let mut destination = vec![
        Object::Reference(page_id),
        Object::Name(original.kind.pdf_name().to_vec()),
    ];
    destination.extend(
        original
            .coordinates
            .iter()
            .map(|value| value.map(number_object).unwrap_or(Object::Null)),
    );
    Ok(Some(Object::Array(destination)))
}

fn is_legacy_dests_only(document: &impl PdfObjectSource, name: &str) -> Result<bool> {
    let catalog = document.dictionary(document.root_id()?)?;
    let in_legacy_dests = catalog
        .get(b"Dests")
        .ok()
        .and_then(|dests| document.resolved(dests).ok())
        .and_then(|dests| dests.as_dict().ok())
        .is_some_and(|dests| dests.has(name.as_bytes()));
    Ok(in_legacy_dests
        && crate::catalog::find_name_tree_dest(document, catalog, name.as_bytes()).is_none())
}

pub(crate) fn validate_bookmark_destination(
    document: &impl PdfObjectSource,
    page_resolver: &PageLookup<'_>,
    bookmark: &Dictionary,
    item: &BookmarkEntry,
) -> Result<()> {
    if let Some(destination) = source_bookmark_destination(document, page_resolver, item)? {
        if bookmark.get(b"Dest")? != &destination {
            return Err("Bookmark original destination did not match the request".into());
        }
        return Ok(());
    }
    if let Some(page_index) = item.page_index {
        let page_id = page_resolver.page_id(
            document,
            page_index
                .checked_add(1)
                .ok_or("Invalid bookmark page index")?,
        )?;
        let page_view = resolve_page_view(document, page_id)?;
        let (expected_left, expected_top) = resolve_bookmark_destination_position(
            page_view,
            resolve_page_rotation(document, page_id)?,
            item.page_y_ratio,
        );
        let destination = bookmark.get(b"Dest")?.as_array()?;
        if destination.len() != 5
            || destination[0].as_reference()? != page_id
            || destination[1].as_name()? != b"XYZ"
            || match expected_left {
                Some(left) => (f64::from(destination[2].as_float()?) - left).abs() > 0.01,
                None => !destination[2].is_null(),
            }
            || (f64::from(destination[3].as_float()?) - expected_top).abs() > 0.01
            || !destination[4].is_null()
        {
            return Err("Bookmark destination did not match the requested page position".into());
        }
        return Ok(());
    }

    if bookmark.get(b"Dest").is_ok() {
        return Err("Bookmark unexpectedly retained a destination".into());
    }
    if let Some(action) = &item.original_action {
        if bookmark.get(b"A")? != &bookmark_action_object(action)? {
            return Err("Bookmark action did not match the request".into());
        }
    }
    Ok(())
}

pub(crate) fn resolve_bookmark_destination_position(
    page_view: PdfRect,
    page_rotation: i64,
    page_y_ratio: Option<f64>,
) -> (Option<f64>, f64) {
    let ratio = page_y_ratio.unwrap_or(0.0).clamp(0.0, 1.0);
    let (left, top) = pdf_point_from_marker_point(0.0, ratio, page_view, page_rotation);
    (matches!(page_rotation, 90 | 270).then_some(left), top)
}

pub(crate) fn set_bookmark_destination(
    base_document: &impl PdfObjectSource,
    page_resolver: &PageLookup<'_>,
    dict: &mut Dictionary,
    item: &BookmarkEntry,
) -> Result<()> {
    if let Some(destination) = source_bookmark_destination(base_document, page_resolver, item)? {
        dict.set("Dest", destination);
        return Ok(());
    }
    if let Some(page_index) = item.page_index {
        let page_number = page_index
            .checked_add(1)
            .ok_or("Invalid bookmark page index")?;
        let page_id = page_resolver.page_id(base_document, page_number)?;
        let page_view = resolve_page_view(base_document, page_id)?;
        let page_rotation = resolve_page_rotation(base_document, page_id)?;
        let (destination_left, destination_top) =
            resolve_bookmark_destination_position(page_view, page_rotation, item.page_y_ratio);
        dict.set(
            "Dest",
            Object::Array(vec![
                Object::Reference(page_id),
                Object::Name(b"XYZ".to_vec()),
                destination_left.map(number_object).unwrap_or(Object::Null),
                number_object(destination_top),
                Object::Null,
            ]),
        );
        return Ok(());
    }
    if let Some(action) = &item.original_action {
        dict.set("A", bookmark_action_object(action)?);
    }
    Ok(())
}

pub(crate) fn set_bookmark_style(dict: &mut Dictionary, item: &BookmarkEntry) {
    let flags = (if item.italic { 1 } else { 0 }) | (if item.bold { 2 } else { 0 });
    if flags > 0 {
        dict.set("F", Object::Integer(flags));
    }
    if let Some(rgb) = parse_pdf_color(item.color.as_deref()) {
        dict.set(
            "C",
            Object::Array(vec![
                number_object(rgb[0]),
                number_object(rgb[1]),
                number_object(rgb[2]),
            ]),
        );
    }
}

const MANAGED_OUTLINE_ITEM_KEYS: &[&[u8]] = &[
    b"Title", b"Parent", b"Prev", b"Next", b"First", b"Last", b"Count", b"Dest", b"A", b"F", b"C",
];
const MANAGED_OUTLINES_ROOT_KEYS: &[&[u8]] = &[b"Type", b"First", b"Last", b"Count"];

type OutlineFileSpec = (Option<Vec<u8>>, Option<Vec<u8>>);
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum OutlineDestPage {
    Ref(ObjectId),
    Index(i64),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum OutlineTargetKey {
    DestArray {
        page: OutlineDestPage,
        kind: Vec<u8>,
        coords: Vec<Option<i64>>,
    },
    NamedDest(Vec<u8>),
    Action {
        subtype: Vec<u8>,
        uri: Option<Vec<u8>>,
        file: Option<OutlineFileSpec>,
        dest: Option<Box<OutlineTargetKey>>,
        named: Option<Vec<u8>>,
        js: Option<Vec<u8>>,
        new_window: Option<bool>,
    },
}

struct ExistingOutlineNode {
    target_key: Option<OutlineTargetKey>,
    closed: bool,
    preserved_fields: Vec<(Vec<u8>, Object)>,
    children: Vec<usize>,
}

#[derive(Default)]
struct ExistingOutline {
    root_fields: Vec<(Vec<u8>, Object)>,
    roots: Vec<usize>,
    nodes: Vec<ExistingOutlineNode>,
}

struct MatchedOutlineNode {
    closed: bool,
    fields: Vec<(Vec<u8>, Object)>,
    children: Vec<MatchedOutlineNode>,
}

#[derive(Default)]
struct PreservedOutline {
    root_fields: Vec<(Vec<u8>, Object)>,
    items: Vec<MatchedOutlineNode>,
}

fn canonical_coord(document: &impl PdfObjectSource, object: &Object) -> Option<Option<i64>> {
    let resolved = document.resolved(object).ok()?;
    match resolved {
        Object::Null => Some(None),
        value => {
            let number = f64::from(value.as_float().ok()?);
            number
                .is_finite()
                .then(|| Some((number * 100.0).round() as i64))
        }
    }
}

fn canonical_dest_object(
    document: &impl PdfObjectSource,
    object: &Object,
) -> Option<OutlineTargetKey> {
    let resolved = document.resolved(object).ok()?;
    match resolved {
        Object::Name(bytes) | Object::String(bytes, _) => {
            Some(OutlineTargetKey::NamedDest(bytes.clone()))
        }
        Object::Array(items) => {
            let page = match items.first()? {
                Object::Reference(id) => OutlineDestPage::Ref(*id),
                first => match document.resolved(first).ok()? {
                    Object::Integer(index) => OutlineDestPage::Index(*index),
                    _ => return None,
                },
            };
            let kind = document
                .resolved(items.get(1)?)
                .ok()?
                .as_name()
                .ok()?
                .to_vec();
            let coords = items[2..]
                .iter()
                .map(|value| canonical_coord(document, value))
                .collect::<Option<Vec<_>>>()?;
            Some(OutlineTargetKey::DestArray { page, kind, coords })
        }
        _ => None,
    }
}

fn resolved_string_bytes(document: &impl PdfObjectSource, object: &Object) -> Option<Vec<u8>> {
    match document.resolved(object).ok()? {
        Object::String(bytes, _) => Some(bytes.clone()),
        _ => None,
    }
}

fn canonical_filespec(document: &impl PdfObjectSource, object: &Object) -> Option<OutlineFileSpec> {
    match document.resolved(object).ok()? {
        Object::String(bytes, _) => Some((None, Some(bytes.clone()))),
        Object::Dictionary(dict) => {
            let uf = dict
                .get(b"UF")
                .ok()
                .and_then(|value| resolved_string_bytes(document, value));
            let f = dict
                .get(b"F")
                .ok()
                .and_then(|value| resolved_string_bytes(document, value));
            Some((uf, f))
        }
        _ => None,
    }
}

fn resolve_outline_dict<'a>(
    document: &'a impl PdfObjectSource,
    object: &'a Object,
) -> Option<&'a Dictionary> {
    document.resolved(object).ok()?.as_dict().ok()
}

fn outline_target_key(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
) -> Option<OutlineTargetKey> {
    if let Ok(dest) = dict.get(b"Dest") {
        if let Some(key) = canonical_dest_object(document, dest) {
            return Some(key);
        }
    }
    let action = dict
        .get(b"A")
        .ok()
        .and_then(|value| resolve_outline_dict(document, value))?;
    let subtype = action
        .get(b"S")
        .ok()
        .and_then(|value| document.resolved(value).ok())
        .and_then(|value| value.as_name().ok())?
        .to_vec();
    if subtype == b"GoTo" {
        return action
            .get(b"D")
            .ok()
            .and_then(|dest| canonical_dest_object(document, dest));
    }
    let uri = action
        .get(b"URI")
        .ok()
        .and_then(|value| resolved_string_bytes(document, value));
    let file = action
        .get(b"F")
        .ok()
        .and_then(|value| canonical_filespec(document, value));
    let dest = action
        .get(b"D")
        .ok()
        .and_then(|value| canonical_dest_object(document, value))
        .map(Box::new);
    let named = action
        .get(b"N")
        .ok()
        .and_then(|value| document.resolved(value).ok())
        .and_then(|value| value.as_name().ok())
        .map(<[u8]>::to_vec);
    let js = action
        .get(b"JS")
        .ok()
        .and_then(|value| resolved_string_bytes(document, value));
    let new_window = action
        .get(b"NewWindow")
        .ok()
        .and_then(|value| document.resolved(value).ok())
        .and_then(|value| value.as_bool().ok());
    Some(OutlineTargetKey::Action {
        subtype,
        uri,
        file,
        dest,
        named,
        js,
        new_window,
    })
}

/// Only intermediate batches point back to the input tree. The last append
/// restores the source root's own extension fields before publication.
pub(crate) const OUTLINE_SOURCE: &[u8] = b"EVBOutlineSource";

fn collect_unmanaged_fields(dict: &Dictionary, managed: &[&[u8]]) -> Vec<(Vec<u8>, Object)> {
    dict.iter()
        .filter(|(key, _)| !managed.contains(&key.as_slice()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

fn read_existing_outline(
    document: &impl PdfObjectSource,
    outlines_object: &Object,
) -> ExistingOutline {
    let Some(outlines) = resolve_outline_dict(document, outlines_object) else {
        return ExistingOutline::default();
    };
    let mut existing = ExistingOutline {
        root_fields: collect_unmanaged_fields(outlines, MANAGED_OUTLINES_ROOT_KEYS),
        roots: Vec::new(),
        nodes: Vec::new(),
    };
    let mut state = CatalogWalkState::new();
    existing.roots = read_existing_outline_level(
        document,
        outlines.get(b"First").ok(),
        0,
        &mut state,
        &mut existing.nodes,
    );
    existing
}

fn read_existing_outline_level(
    document: &impl PdfObjectSource,
    first: Option<&Object>,
    depth: usize,
    state: &mut CatalogWalkState,
    nodes: &mut Vec<ExistingOutlineNode>,
) -> Vec<usize> {
    if depth >= CATALOG_WALK_DEPTH_LIMIT {
        return Vec::new();
    }
    let mut ids = Vec::new();
    let mut current = first.cloned();
    while let Some(current_object) = current {
        if !state.enter(&current_object) {
            break;
        }
        let Some(dict) = resolve_outline_dict(document, &current_object) else {
            break;
        };
        let target_key = outline_target_key(document, dict);
        let closed = dict
            .get(b"Count")
            .ok()
            .and_then(|value| document.resolved(value).ok())
            .and_then(|value| value.as_i64().ok())
            .is_some_and(|count| count < 0);
        let preserved_fields = collect_unmanaged_fields(dict, MANAGED_OUTLINE_ITEM_KEYS);
        let first_child = dict.get(b"First").ok().cloned();
        let next = dict.get(b"Next").ok().cloned();

        let node_id = nodes.len();
        nodes.push(ExistingOutlineNode {
            target_key,
            closed,
            preserved_fields,
            children: Vec::new(),
        });
        let children =
            read_existing_outline_level(document, first_child.as_ref(), depth + 1, state, nodes);
        nodes[node_id].children = children;
        ids.push(node_id);
        current = next;
    }
    ids
}

/// Desktop edits carry the position in the working PDF, even after a move.
/// Older callers provide no identities. Only reuse a compatible destination
/// at the same path, never search siblings by title.
fn preserve_level(
    document: &impl PdfObjectSource,
    resolver: &PageLookup<'_>,
    items: &[BookmarkEntry],
    existing: &ExistingOutline,
    siblings: &[usize],
    indices: &mut Option<std::slice::Iter<'_, Option<usize>>>,
) -> Result<Vec<MatchedOutlineNode>> {
    let mut result = Vec::with_capacity(items.len());
    for (position, item) in items.iter().enumerate() {
        let old = if let Some(ids) = indices {
            ids.next()
                .copied()
                .flatten()
                .and_then(|i| existing.nodes.get(i))
        } else if let Some(&id) = siblings.get(position) {
            let mut probe = Dictionary::new();
            set_bookmark_destination(document, resolver, &mut probe, item)?;
            let node = &existing.nodes[id];
            (outline_target_key(document, &probe) == node.target_key).then_some(node)
        } else {
            None
        };
        result.push(MatchedOutlineNode {
            closed: old.is_some_and(|node| node.closed),
            fields: old
                .map(|node| node.preserved_fields.clone())
                .unwrap_or_default(),
            children: preserve_level(
                document,
                resolver,
                &item.items,
                existing,
                old.map_or(&[], |node| node.children.as_slice()),
                indices,
            )?,
        });
    }
    Ok(result)
}

struct OutlineLevel {
    first: Option<ObjectId>,
    last: Option<ObjectId>,
    visible_count: i64,
}

/// New outline objects, numbered after the target's highest object number.
struct OutlineObjects {
    max_id: u32,
    objects: Vec<(ObjectId, Dictionary)>,
}

impl OutlineObjects {
    fn after(target: &impl PdfObjectStore) -> Self {
        Self {
            max_id: target.max_id(),
            objects: Vec::new(),
        }
    }

    fn next_id(&mut self) -> ObjectId {
        self.max_id += 1;
        (self.max_id, 0)
    }

    /// Builds `items` under `parent_ref`, reading page targets from `source`.
    /// Siblings take consecutive numbers before any of their children.
    fn level(
        &mut self,
        source: &impl PdfObjectSource,
        page_resolver: &PageLookup<'_>,
        items: &[BookmarkEntry],
        parent_ref: ObjectId,
        preserved: Option<&[MatchedOutlineNode]>,
    ) -> Result<OutlineLevel> {
        let ids = items.iter().map(|_| self.next_id()).collect::<Vec<_>>();
        let mut visible_count = 0_i64;
        for (index, item) in items.iter().enumerate() {
            let title = encode_pdf_text_string(&item.title);
            let mut dict =
                dictionary! {"Title" => Object::String(title, StringFormat::Hexadecimal)};
            set_bookmark_destination(source, page_resolver, &mut dict, item)?;
            set_bookmark_style(&mut dict, item);
            dict.set("Parent", Object::Reference(parent_ref));
            if let Some(previous) = index.checked_sub(1).map(|previous| ids[previous]) {
                dict.set("Prev", Object::Reference(previous));
            }
            if let Some(next) = ids.get(index + 1) {
                dict.set("Next", Object::Reference(*next));
            }
            let matched = preserved.and_then(|nodes| nodes.get(index));
            let children = self.level(
                source,
                page_resolver,
                &item.items,
                ids[index],
                matched.map(|node| node.children.as_slice()),
            )?;
            let closed = matched.is_some_and(|node| node.closed);
            if let (Some(first), Some(last)) = (children.first, children.last) {
                dict.set("First", Object::Reference(first));
                dict.set("Last", Object::Reference(last));
                if children.visible_count > 0 {
                    let count = if closed {
                        -children.visible_count
                    } else {
                        children.visible_count
                    };
                    dict.set("Count", Object::Integer(count));
                }
            }
            if let Some(node) = matched {
                for (key, value) in &node.fields {
                    dict.set(key.clone(), value.clone());
                }
            }
            visible_count += if closed {
                1
            } else {
                1 + children.visible_count
            };
            self.objects.push((ids[index], dict));
        }
        Ok(OutlineLevel {
            first: ids.first().copied(),
            last: ids.last().copied(),
            visible_count,
        })
    }

    /// Builds the whole outline and returns its `/Outlines` reference, or
    /// `None` for an empty outline.
    fn outline(
        &mut self,
        source: &impl PdfObjectSource,
        page_resolver: &PageLookup<'_>,
        items: &[BookmarkEntry],
        preserved: &PreservedOutline,
    ) -> Result<Option<ObjectId>> {
        if items.is_empty() {
            return Ok(None);
        }
        let outlines_ref = self.next_id();
        let level = self.level(
            source,
            page_resolver,
            items,
            outlines_ref,
            (!preserved.items.is_empty()).then_some(preserved.items.as_slice()),
        )?;
        let Some((first, last)) = level.first.zip(level.last) else {
            return Ok(None);
        };
        let mut root = dictionary! {
            "Type" => "Outlines",
            "First" => first,
            "Last" => last,
            "Count" => level.visible_count,
        };
        for (key, value) in &preserved.root_fields {
            root.set(key.clone(), value.clone());
        }
        self.objects.push((outlines_ref, root));
        Ok(Some(outlines_ref))
    }

    fn add_to(self, target: &mut impl PdfObjectStore) {
        for (id, dict) in self.objects {
            target.put_object(id, Object::Dictionary(dict));
        }
    }
}

fn set_catalog_outlines(catalog: &mut Dictionary, outlines: Option<ObjectId>) {
    match outlines {
        Some(outlines) => catalog.set("Outlines", Object::Reference(outlines)),
        None => drop(catalog.remove(b"Outlines")),
    }
}

fn normalized_bookmarks(
    source: &impl PdfObjectSource,
    page_resolver: &PageLookup<'_>,
    bookmarks: &BookmarksMutation,
) -> Result<Vec<BookmarkEntry>> {
    assert_mutation_page_count_with_resolver(
        page_resolver,
        bookmarks.total_pages,
        "Bookmark mutation",
    )?;
    let normalized = normalize_bookmark_entries(
        &bookmarks.items,
        bookmarks.total_pages,
        &bookmarks.untitled_label,
    );
    validate_bookmark_source_references(source, &normalized)?;
    Ok(normalized)
}

/// Writes the outline. A later chunk of a chunked save (`continuation`)
/// appends its items under the outline item its bookmark path names; any
/// other save replaces the outline.
pub(crate) fn set_bookmarks(
    document: &mut impl PdfObjectStore,
    bookmarks: &BookmarksMutation,
    continuation: Option<&NativeMutationContinuation>,
) -> Result<()> {
    // A page-local load holds only the pages the bookmarks name.
    let located = document.located_pages().cloned();
    let page_resolver = PageLookup::new(document, located.as_ref())?;
    let normalized = normalized_bookmarks(document, &page_resolver, bookmarks)?;
    let chunk =
        continuation.filter(|value| value.family == NativeMutationContinuationFamily::Bookmarks);
    let current = document
        .dictionary(document.root_id()?)?
        .get(b"Outlines")
        .ok()
        .cloned();
    let history_root = bookmarks.source.as_ref().and_then(|source| source.root);
    let original = if let Some(root) = history_root {
        let dict = document.dictionary(root)?;
        if dict.has(b"Parent") || !dict.has(b"First") || !dict.has(b"Last") {
            return Err("Invalid bookmark history root".into());
        }
        Some(Object::Reference(root))
    } else {
        match chunk {
            None => current,
            Some(_) if bookmarks.source.is_some() => current
                .as_ref()
                .and_then(|root| resolve_outline_dict(document, root))
                .and_then(|root| root.get(OUTLINE_SOURCE).ok())
                .cloned(),
            Some(_) => None,
        }
    };
    let existing = original
        .as_ref()
        .map(|root| read_existing_outline(document, root))
        .unwrap_or_default();
    let mut indices = bookmarks
        .source
        .as_ref()
        .map(|source| source.indices.iter());
    let mut preserved = PreservedOutline {
        items: preserve_level(
            document,
            &page_resolver,
            &normalized,
            &existing,
            &existing.roots,
            &mut indices,
        )?,
        root_fields: existing.root_fields,
    };
    if let Some(chunk) = chunk {
        let closed = bookmarks
            .source
            .as_ref()
            .and_then(|source| source.parent)
            .and_then(|id| existing.nodes.get(id))
            .is_some_and(|node| node.closed);
        append_bookmarks(
            document,
            &page_resolver,
            &normalized,
            &chunk.bookmark_path,
            &preserved.items,
            closed,
        )?;
        if history_root.is_none()
            && original.is_some()
            && chunk.chunk_index + 1 == chunk.chunk_count
        {
            let root = document
                .dictionary(document.root_id()?)?
                .get(b"Outlines")?
                .as_reference()?;
            let dict = document.dictionary_mut(root)?;
            dict.remove(OUTLINE_SOURCE);
            if let Some((key, value)) = preserved
                .root_fields
                .into_iter()
                .find(|(key, _)| key == OUTLINE_SOURCE)
            {
                dict.set(key, value);
            }
        }
        return Ok(());
    }
    if history_root.is_none() && bookmarks.source.as_ref().is_some_and(|source| source.more) {
        if let Some(root) = original {
            preserved.root_fields.push((OUTLINE_SOURCE.to_vec(), root));
        }
    }
    let mut objects = OutlineObjects::after(document);
    let outlines = objects.outline(document, &page_resolver, &normalized, &preserved)?;
    objects.add_to(document);
    let catalog_id = document.root_id()?;
    set_catalog_outlines(document.dictionary_mut(catalog_id)?, outlines);
    Ok(())
}

pub(crate) fn outline_level_item_at(
    document: &impl PdfObjectSource,
    parent_id: ObjectId,
    index: u32,
) -> Result<ObjectId> {
    let parent = document.dictionary(parent_id)?;
    let mut current = parent.get(b"First")?.as_reference()?;
    for _ in 0..index {
        current = document.dictionary(current)?.get(b"Next")?.as_reference()?;
    }
    Ok(current)
}

fn read_outline_count(document: &impl PdfObjectSource, object_id: ObjectId) -> i64 {
    document
        .dictionary(object_id)
        .ok()
        .and_then(|dict| dict.get(b"Count").ok())
        .and_then(|value| document.resolved(value).ok())
        .and_then(|value| value.as_i64().ok())
        .unwrap_or(0)
}

fn append_bookmarks(
    document: &mut impl PdfObjectStore,
    page_resolver: &PageLookup<'_>,
    items: &[BookmarkEntry],
    bookmark_path: &[u32],
    preserved: &[MatchedOutlineNode],
    closed_shell: bool,
) -> Result<()> {
    let catalog_id = document.root_id()?;
    let outlines_id = document
        .dictionary(catalog_id)?
        .get(b"Outlines")?
        .as_reference()?;
    let mut parent_id = outlines_id;
    let mut ancestor_ids = vec![outlines_id];
    // The chunk rewrites the outline path it extends, even with no items.
    document.object_mut(catalog_id)?;
    document.object_mut(outlines_id)?;
    for index in bookmark_path {
        parent_id = outline_level_item_at(document, parent_id, *index)?;
        document.object_mut(parent_id)?;
        ancestor_ids.push(parent_id);
    }
    if items.is_empty() {
        return Ok(());
    }
    let mut objects = OutlineObjects::after(document);
    let tree = objects.level(document, page_resolver, items, parent_id, Some(preserved))?;
    objects.add_to(document);
    let (Some(first), Some(last)) = (tree.first, tree.last) else {
        return Ok(());
    };
    let previous_last = document
        .dictionary(parent_id)
        .ok()
        .and_then(|dict| dict.get(b"Last").ok())
        .and_then(|value| value.as_reference().ok());
    if let Some(previous_last) = previous_last {
        document
            .dictionary_mut(previous_last)?
            .set("Next", Object::Reference(first));
        document
            .dictionary_mut(first)?
            .set("Prev", Object::Reference(previous_last));
    } else {
        document
            .dictionary_mut(parent_id)?
            .set("First", Object::Reference(first));
    }
    let parent_previous_count = read_outline_count(document, parent_id);
    let parent = document.dictionary_mut(parent_id)?;
    parent.set("Last", Object::Reference(last));
    if closed_shell && previous_last.is_none() && parent_id != outlines_id {
        parent.set("Count", Object::Integer(-tree.visible_count));
        return Ok(());
    }
    add_outline_visible_count(parent, parent_previous_count, tree.visible_count);
    let mut child_was_open = parent_previous_count >= 0;
    for &ancestor_id in ancestor_ids
        .iter()
        .take(ancestor_ids.len().saturating_sub(1))
        .rev()
    {
        if !child_was_open {
            break;
        }
        let previous_count = read_outline_count(document, ancestor_id);
        child_was_open = previous_count >= 0;
        add_outline_visible_count(
            document.dictionary_mut(ancestor_id)?,
            previous_count,
            tree.visible_count,
        );
    }
    Ok(())
}

fn add_outline_visible_count(dictionary: &mut Dictionary, previous_count: i64, delta: i64) {
    let count = if previous_count < 0 {
        previous_count.saturating_sub(delta)
    } else {
        previous_count.saturating_add(delta)
    };
    dictionary.set("Count", Object::Integer(count));
}
