use super::*;
use evb_native_support::pdf_catalog::{
    normalize_bookmark_color, BookmarkOriginalDestination, BookmarkSourceTarget,
};
use evb_pdf_reader::catalog::{
    resolve_catalog_dictionary, CatalogWalkState, CATALOG_WALK_DEPTH_LIMIT,
};
use evb_pdf_reader::outline::names::named_dest_object;
#[cfg(test)]
pub(crate) use evb_pdf_reader::outline::read_pdf_outline;
pub(crate) use evb_pdf_reader::outline::{
    actions::{bookmark_action_object, bookmark_name_object},
    collect_catalog_page_indices, names,
};
use lopdf::dictionary;

pub(crate) fn resolve_mutation_bookmark_source_targets(
    document: &impl PdfObjectSource,
    items: &mut [MutationBookmarkEntry],
) -> Result<()> {
    fn to_entries(items: &[MutationBookmarkEntry]) -> Vec<BookmarkEntry> {
        items
            .iter()
            .map(|item| BookmarkEntry {
                title: item.title.clone(),
                page_index: item.page_index,
                page_y_ratio: item.page_y_ratio,
                named_dest: item.named_dest.clone(),
                original_destination: item.original_destination.clone(),
                original_action: item.original_action.clone(),
                original_named_dest: item.original_named_dest.clone(),
                bold: item.bold,
                italic: item.italic,
                color: item.color.clone(),
                items: to_entries(&item.items),
            })
            .collect()
    }
    fn copy_back(target: &mut [MutationBookmarkEntry], resolved: Vec<BookmarkEntry>) {
        for (dst, src) in target.iter_mut().zip(resolved) {
            dst.page_index = src.page_index;
            dst.page_y_ratio = src.page_y_ratio;
            dst.named_dest = src.named_dest;
            dst.original_destination = src.original_destination;
            dst.original_action = src.original_action;
            dst.original_named_dest = src.original_named_dest;
            copy_back(&mut dst.items, src.items);
        }
    }
    let mut entries = to_entries(items);
    names::resolve_bookmark_source_targets(document, &mut entries)?;
    copy_back(items, entries);
    Ok(())
}

pub(crate) fn normalize_mutation_bookmark_entries(
    items: &[MutationBookmarkEntry],
    total_pages: u32,
    untitled_label: &str,
) -> Vec<MutationBookmarkEntry> {
    if total_pages == 0 {
        return Vec::new();
    }
    let max_page_index = total_pages - 1;
    items
        .iter()
        .map(|item| {
            let title = item.title.trim();
            let named_dest = item
                .named_dest
                .clone()
                .filter(|name| !name.trim().is_empty());
            MutationBookmarkEntry {
                title: if title.is_empty() {
                    untitled_label.to_string()
                } else {
                    title.to_string()
                },
                page_index: item
                    .page_index
                    .map(|page_index| page_index.min(max_page_index)),
                page_y_ratio: item
                    .page_y_ratio
                    .filter(|value| value.is_finite())
                    .map(|value| value.clamp(0.0, 1.0)),
                named_dest,
                original_destination: item.original_destination.clone(),
                original_action: item.original_action.clone(),
                original_named_dest: item.original_named_dest.clone(),
                source_action_item: item.source_action_item,
                bold: item.bold,
                italic: item.italic,
                color: normalize_bookmark_color(item.color.as_deref()),
                items: normalize_mutation_bookmark_entries(
                    &item.items,
                    total_pages,
                    untitled_label,
                ),
            }
        })
        .collect()
}

/// Walks the PDF's `/Outlines` tree in lockstep with the serialized bookmark
/// DTOs and records `sourceActionItem` on every outline item whose `/A` entry
/// must survive untouched (non-`GoTo` actions, actions with `/Next` chains, or
/// unresolvable `GoTo` actions) unless the reader changes that bookmark's target.
pub(crate) fn attach_source_action_items(
    document: &impl PdfObjectSource,
    bookmarks: &mut [serde_json::Value],
) {
    let Ok(catalog) = document.root_id().and_then(|id| document.dictionary(id)) else {
        return;
    };
    let Ok(outlines_value) = catalog.get(b"Outlines") else {
        return;
    };
    let Ok(outlines) = resolve_catalog_dictionary(document, outlines_value, "outlines") else {
        return;
    };
    let mut state = CatalogWalkState::default();
    attach_source_action_level(
        document,
        outlines.get(b"First").ok(),
        bookmarks,
        0,
        &mut state,
    );
}

fn attach_source_action_level(
    document: &impl PdfObjectSource,
    first: Option<&Object>,
    bookmarks: &mut [serde_json::Value],
    depth: usize,
    state: &mut CatalogWalkState,
) {
    if depth >= CATALOG_WALK_DEPTH_LIMIT {
        return;
    }
    let mut current = first.cloned();
    let mut index = 0usize;
    while let Some(current_object) = current {
        if !state.enter(&current_object) {
            break;
        }
        let Ok(dictionary) = resolve_catalog_dictionary(document, &current_object, "outline")
        else {
            break;
        };
        if let Some(entry) = bookmarks
            .get_mut(index)
            .and_then(serde_json::Value::as_object_mut)
        {
            if let Ok(item_id) = current_object.as_reference() {
                if should_attach_source_action(document, dictionary, entry) {
                    entry.insert(
                        "sourceActionItem".to_string(),
                        serde_json::json!({"num": item_id.0, "gen": item_id.1}),
                    );
                }
            }
            if let Some(children) = entry
                .get_mut("items")
                .and_then(serde_json::Value::as_array_mut)
            {
                attach_source_action_level(
                    document,
                    dictionary.get(b"First").ok(),
                    children,
                    depth + 1,
                    state,
                );
            }
        }
        index += 1;
        current = dictionary.get(b"Next").ok().cloned();
    }
}

fn should_attach_source_action(
    document: &impl PdfObjectSource,
    dictionary: &Dictionary,
    entry: &serde_json::Map<String, serde_json::Value>,
) -> bool {
    let Ok(raw_action) = dictionary.get(b"A") else {
        return false;
    };
    if raw_action.is_null() {
        return false;
    }
    if dictionary.get(b"Dest").ok().is_some_and(|v| !v.is_null()) {
        return false;
    }
    let action_dict = resolve_catalog_dictionary(document, raw_action, "outline action").ok();
    let is_plain_goto = action_dict.is_some_and(|action| {
        action
            .get(b"S")
            .ok()
            .and_then(|value| document.resolved(value).ok())
            .and_then(|value| value.as_name().ok())
            .is_some_and(|kind| kind == b"GoTo")
            && action.get(b"Next").ok().is_none_or(Object::is_null)
    });
    let has_resolved_target = entry.get("pageIndex").is_some_and(|v| !v.is_null())
        || entry.get("namedDest").is_some_and(|v| !v.is_null())
        || entry
            .get("originalDestination")
            .is_some_and(|v| !v.is_null());
    !(is_plain_goto && has_resolved_target)
}

fn source_bookmark_action(
    document: &impl PdfObjectSource,
    source_item: BookmarkObjectRef,
) -> Result<Object> {
    if source_item.num == 0 {
        return Err("Invalid bookmark source action item reference".into());
    }
    let id = (source_item.num, source_item.gen);
    let dict = document
        .dictionary(id)
        .map_err(|_| "Bookmark source action item was not found in the document")?;
    if matches!(
        dict.get(b"Type").and_then(Object::as_name),
        Ok(b"Page" | b"Pages" | b"Catalog" | b"Annot")
    ) {
        return Err("Bookmark source action item is not an outline item".into());
    }
    let action = dict
        .get(b"A")
        .map_err(|_| "Bookmark source action item has no action")?;
    if action.is_null() {
        return Err("Bookmark source action item has no action".into());
    }
    Ok(action.clone())
}

fn action_named_dest_text(document: &impl PdfObjectSource, value: &Object) -> Option<String> {
    match document.resolved(value).ok()? {
        Object::Name(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
        other @ Object::String(..) => pdf_string_to_text(other),
        _ => None,
    }
}

fn source_action_matches_target(
    document: &impl PdfObjectSource,
    page_resolver: &PageLookup<'_>,
    action: &Object,
    item: &MutationBookmarkEntry,
) -> Result<bool> {
    let Some(action_dict) = document
        .resolved(action)
        .ok()
        .and_then(|value| value.as_dict().ok())
    else {
        return Ok(false);
    };
    if action_dict
        .get(b"S")
        .ok()
        .and_then(|value| document.resolved(value).ok())
        .and_then(|value| value.as_name().ok())
        != Some(b"GoTo".as_slice())
    {
        return Ok(false);
    }
    let Ok(raw_dest) = action_dict.get(b"D") else {
        return Ok(false);
    };
    if let Some(name) = item.named_dest.as_deref() {
        return Ok(action_named_dest_text(document, raw_dest)
            .is_some_and(|source_name| source_name == name));
    }
    let Some(original) = &item.original_destination else {
        return Ok(false);
    };
    let expected_page = match (item.page_index, &original.source_target) {
        (Some(index), BookmarkSourceTarget::PageIndex(orig_index)) if index == *orig_index => {
            page_resolver.page_id(
                document,
                index.checked_add(1).ok_or("Invalid bookmark page index")?,
            )?
        }
        (None, BookmarkSourceTarget::Reference { num, gen }) => (*num, *gen),
        _ => return Ok(false),
    };
    let Ok(resolved_dest) = document.resolved(raw_dest) else {
        return Ok(false);
    };
    let Ok(array) = resolved_dest.as_array() else {
        return Ok(false);
    };
    Ok(array.first().and_then(|first| first.as_reference().ok()) == Some(expected_page))
}

fn preserved_source_action(
    document: &impl PdfObjectSource,
    page_resolver: &PageLookup<'_>,
    item: &MutationBookmarkEntry,
) -> Result<Option<Object>> {
    let Some(source_item) = item.source_action_item else {
        return Ok(None);
    };
    let action = source_bookmark_action(document, source_item)?;
    if item.page_index.is_none() && item.named_dest.is_none() && item.original_destination.is_none()
    {
        return Ok(Some(action));
    }
    if source_action_matches_target(document, page_resolver, &action, item)? {
        return Ok(Some(action));
    }
    Ok(None)
}

fn validate_bookmark_source_references(
    document: &impl PdfObjectSource,
    items: &[MutationBookmarkEntry],
) -> Result<()> {
    fn collect(items: &[MutationBookmarkEntry], references: &mut HashSet<ObjectId>) {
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
    item: &MutationBookmarkEntry,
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
    item: &MutationBookmarkEntry,
) -> Result<()> {
    if let Some(expected_action) = preserved_source_action(document, page_resolver, item)? {
        if bookmark.get(b"Dest").is_ok() {
            return Err("Bookmark unexpectedly retained a destination".into());
        }
        if bookmark.get(b"A")? != &expected_action {
            return Err("Bookmark action did not match the request".into());
        }
        return Ok(());
    }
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
    item: &MutationBookmarkEntry,
) -> Result<()> {
    if let Some(action) = preserved_source_action(base_document, page_resolver, item)? {
        dict.set("A", action);
        return Ok(());
    }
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

pub(crate) fn set_bookmark_style(dict: &mut Dictionary, item: &MutationBookmarkEntry) {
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
        items: &[MutationBookmarkEntry],
        parent_ref: ObjectId,
    ) -> Result<OutlineLevel> {
        let ids = items.iter().map(|_| self.next_id()).collect::<Vec<_>>();
        let mut visible_count = 0;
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
            let children = self.level(source, page_resolver, &item.items, ids[index])?;
            if let (Some(first), Some(last)) = (children.first, children.last) {
                dict.set("First", Object::Reference(first));
                dict.set("Last", Object::Reference(last));
                if children.visible_count > 0 {
                    dict.set("Count", Object::Integer(children.visible_count));
                }
            }
            visible_count += 1 + children.visible_count;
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
        items: &[MutationBookmarkEntry],
    ) -> Result<Option<ObjectId>> {
        if items.is_empty() {
            return Ok(None);
        }
        let outlines_ref = self.next_id();
        let level = self.level(source, page_resolver, items, outlines_ref)?;
        let Some((first, last)) = level.first.zip(level.last) else {
            return Ok(None);
        };
        self.objects.push((
            outlines_ref,
            dictionary! {
                "Type" => "Outlines",
                "First" => first,
                "Last" => last,
                "Count" => level.visible_count,
            },
        ));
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
) -> Result<Vec<MutationBookmarkEntry>> {
    assert_mutation_page_count_with_resolver(
        page_resolver,
        bookmarks.total_pages,
        "Bookmark mutation",
    )?;
    let normalized = normalize_mutation_bookmark_entries(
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
    if let Some(continuation) =
        continuation.filter(|value| value.family == NativeMutationContinuationFamily::Bookmarks)
    {
        return append_bookmarks(
            document,
            &page_resolver,
            &normalized,
            &continuation.bookmark_path,
        );
    }
    let mut objects = OutlineObjects::after(document);
    let outlines = objects.outline(document, &page_resolver, &normalized)?;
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

fn append_bookmarks(
    document: &mut impl PdfObjectStore,
    page_resolver: &PageLookup<'_>,
    items: &[MutationBookmarkEntry],
    bookmark_path: &[u32],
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
    let tree = objects.level(document, page_resolver, items, parent_id)?;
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
    let parent = document.dictionary_mut(parent_id)?;
    parent.set("Last", Object::Reference(last));
    add_outline_visible_count(parent, tree.visible_count);
    for ancestor_id in ancestor_ids
        .iter()
        .take(ancestor_ids.len().saturating_sub(1))
    {
        add_outline_visible_count(document.dictionary_mut(*ancestor_id)?, tree.visible_count);
    }
    Ok(())
}

fn add_outline_visible_count(dictionary: &mut Dictionary, delta: i64) {
    let previous_count: i64 = dictionary
        .get(b"Count")
        .ok()
        .and_then(|value| value.as_i64().ok())
        .unwrap_or(0);
    let count = if previous_count < 0 {
        previous_count.saturating_sub(delta)
    } else {
        previous_count.saturating_add(delta)
    };
    dictionary.set("Count", Object::Integer(count));
}
