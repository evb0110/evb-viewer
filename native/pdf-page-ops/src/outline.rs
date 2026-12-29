use super::*;
use evb_native_support::pdf_catalog::BookmarkOriginalDestination;
use evb_pdf_reader::outline::names::named_dest_object;
pub(crate) use evb_pdf_reader::outline::{
    actions::{bookmark_action_object, bookmark_name_object},
    collect_catalog_page_indices, names, normalize_bookmark_entries, read_pdf_outline,
};
use lopdf::dictionary;
use std::collections::VecDeque;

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

/// The entries a bookmark's own request decides, as Save writes them.
const BOOKMARK_KEYS: [&[u8]; 5] = [b"Title", b"Dest", b"A", b"F", b"C"];

struct OutlineLevel {
    first: Option<ObjectId>,
    last: Option<ObjectId>,
    visible_count: i64,
}

/// One bookmark of a requested outline, or of the one a file holds.
struct OutlineItem {
    /// What Save writes for the item's own fields; equal for an untouched one.
    fields: Dictionary,
    children: Vec<usize>,
    /// The object in the file; none if that is no bookmark of its own.
    id: Option<ObjectId>,
    open: bool,
}

/// Lists `items` with parents before children and returns the siblings of
/// this level. `id` is the object of the first one, if they are in the file.
fn collect_outline(
    document: &impl PdfObjectSource,
    page_resolver: &PageLookup<'_>,
    items: &[BookmarkEntry],
    mut id: Option<ObjectId>,
    output: &mut Vec<OutlineItem>,
) -> Result<Vec<usize>> {
    let mut siblings = Vec::with_capacity(items.len());
    for item in items {
        let title = encode_pdf_text_string(&item.title);
        let mut fields = dictionary! {"Title" => Object::String(title, StringFormat::Hexadecimal)};
        set_bookmark_destination(document, page_resolver, &mut fields, item)?;
        set_bookmark_style(&mut fields, item);
        let stored = id
            .and_then(|id| document.stored_object(id)?.as_dict().ok())
            .filter(|item| item.has(b"Title"));
        let link = |key: &[u8]| stored?.get(key).ok()?.as_reference().ok();
        let index = output.len();
        siblings.push(index);
        output.push(OutlineItem {
            fields,
            children: Vec::new(),
            id: stored.and(id),
            // A branch without a count is shown folded.
            open: stored.is_none_or(|item| {
                item.get(b"Count")
                    .and_then(|count| document.resolved(count).unwrap_or(count).as_i64())
                    .is_ok_and(|count| count > 0)
            }),
        });
        output[index].children =
            collect_outline(document, page_resolver, &item.items, link(b"First"), output)?;
        id = link(b"Next");
    }
    Ok(siblings)
}

fn visible_count(items: &[OutlineItem], siblings: &[usize]) -> i64 {
    siblings.iter().fold(0, |count, &index| {
        let item = &items[index];
        let below = if item.open {
            visible_count(items, &item.children)
        } else {
            0
        };
        count + 1 + below
    })
}

/// Finds the bookmark of the file each requested one is. One changed place
/// leaves everything before and after it paired in order, equal ones too. The
/// rest pair by all their fields, then as a renamed or as a retargeted one.
fn match_outline(old: &[OutlineItem], new: &[OutlineItem]) -> Vec<Option<usize>> {
    let same = |(old, new): &(&OutlineItem, &OutlineItem)| old.fields == new.fields;
    let head = old.iter().zip(new).take_while(same).count();
    let tail = (old[head..].iter().rev())
        .zip(new[head..].iter().rev())
        .take_while(same)
        .count();
    let (old_end, new_end) = (old.len() - tail, new.len() - tail);
    let mut found = (0..new.len())
        .map(|index| match index {
            _ if index < head => Some(index),
            _ if index >= new_end => Some(index - new_end + old_end),
            _ => None,
        })
        .collect::<Vec<_>>();
    let mut left = (head..old_end).collect::<Vec<_>>();
    for keys in [
        &BOOKMARK_KEYS[..],
        &BOOKMARK_KEYS[1..3],
        &BOOKMARK_KEYS[..1],
    ] {
        let key = |item: &OutlineItem| {
            let fields = keys.iter().map(|key| item.fields.get(key).ok());
            format!("{:?}", fields.collect::<Vec<_>>())
        };
        let mut by_key = HashMap::<_, VecDeque<_>>::new();
        for index in left {
            by_key.entry(key(&old[index])).or_default().push_back(index);
        }
        for index in head..new_end {
            if found[index].is_none() {
                found[index] = by_key
                    .get_mut(&key(&new[index]))
                    .and_then(VecDeque::pop_front);
            }
        }
        left = by_key.into_values().flatten().collect();
        left.sort_unstable();
    }
    found
}

/// Sets or removes entries of the object `id`, and leaves an object that
/// already has them alone.
fn set_entries(
    document: &mut impl PdfObjectStore,
    id: ObjectId,
    entries: Vec<(&[u8], Option<Object>)>,
) -> Result<()> {
    let stored = document.dictionary(id)?;
    if (entries.iter()).any(|(key, value)| stored.get(key).ok() != value.as_ref()) {
        let stored = document.dictionary_mut(id)?;
        for (key, value) in entries {
            match value {
                Some(value) => stored.set(key, value),
                None => drop(stored.remove(key)),
            }
        }
    }
    Ok(())
}

/// Writes `new` under the object `parent`, over the bookmarks of
/// `old_items` that `found` names. Returns the first and last top-level object.
fn write_outline(
    document: &mut impl PdfObjectStore,
    old_items: &[OutlineItem],
    mut new: Vec<OutlineItem>,
    found: &[Option<usize>],
    siblings: &[usize],
    parent: ObjectId,
) -> Result<OutlineLevel> {
    let found = |index: usize| Some(&old_items[(*found.get(index)?)?]);
    for (index, item) in new.iter_mut().enumerate() {
        let old = found(index);
        item.id = old.and_then(|old| old.id);
        item.open = old.is_none_or(|old| old.open || old.children.is_empty());
        if item.id.is_none() {
            let id = document.new_object_id();
            document.put_object(id, Object::Dictionary(Dictionary::new()));
            item.id = Some(id);
        }
    }
    let id = |index: &usize| new[*index].id.map(Object::Reference);
    let levels = std::iter::once((Some(Object::Reference(parent)), siblings)).chain(
        new.iter()
            .map(|item| (item.id.map(Object::Reference), &item.children[..])),
    );
    for (parent, siblings) in levels {
        for (position, &index) in siblings.iter().enumerate() {
            let (item, old) = (&new[index], found(index));
            let value = |item: &OutlineItem, key: &[u8]| item.fields.get(key).ok().cloned();
            let changed = |key: &[u8]| old.is_none_or(|old| value(old, key) != value(item, key));
            let mut entries: Vec<(&[u8], _)> = Vec::new();
            if changed(b"Dest") || changed(b"A") {
                // The structure element is where the old target was.
                entries.extend([(&b"SE"[..], None), (b"Dest", value(item, b"Dest"))]);
                entries.push((b"A", value(item, b"A")));
            }
            for key in [&b"Title"[..], b"F", b"C"] {
                if changed(key) {
                    entries.push((key, value(item, key)));
                }
            }
            let count = visible_count(&new, &item.children);
            if old.map_or(0, |old| visible_count(old_items, &old.children)) != count {
                let count = if item.open { count } else { -count };
                entries.push((b"Count", (count != 0).then_some(Object::Integer(count))));
            }
            entries.extend([
                (&b"Parent"[..], parent.clone()),
                (
                    b"Prev",
                    position.checked_sub(1).and_then(|p| id(&siblings[p])),
                ),
                (b"Next", siblings.get(position + 1).and_then(id)),
                (b"First", item.children.first().and_then(id)),
                (b"Last", item.children.last().and_then(id)),
            ]);
            set_entries(
                document,
                item.id.ok_or("Bookmark without an object")?,
                entries,
            )?;
        }
    }
    Ok(OutlineLevel {
        first: siblings.first().and_then(|&index| new[index].id),
        last: siblings.last().and_then(|&index| new[index].id),
        visible_count: visible_count(&new, siblings),
    })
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

/// Brings the outline to the requested one. Bookmarks nobody changed keep
/// their objects. A later chunk of a chunked save (`continuation`) appends its
/// items under the outline item its bookmark path names.
pub(crate) fn set_bookmarks(
    document: &mut impl PdfObjectStore,
    bookmarks: &BookmarksMutation,
    continuation: Option<&NativeMutationContinuation>,
) -> Result<()> {
    // A page-local load holds only the pages the bookmarks name.
    let located = document.located_pages().cloned();
    let page_resolver = PageLookup::new(document, located.as_ref())?;
    let normalized = normalized_bookmarks(document, &page_resolver, bookmarks)?;
    let mut new = Vec::new();
    let siblings = collect_outline(document, &page_resolver, &normalized, None, &mut new)?;
    if let Some(continuation) =
        continuation.filter(|value| value.family == NativeMutationContinuationFamily::Bookmarks)
    {
        return append_bookmarks(document, new, &siblings, &continuation.bookmark_path);
    }
    let catalog_id = document.root_id()?;
    if new.is_empty() {
        return set_entries(document, catalog_id, vec![(b"Outlines", None)]);
    }
    let outlines = document.dictionary(catalog_id)?.get(b"Outlines");
    let root = outlines.and_then(Object::as_reference).ok();
    // The reader ends a list at a repeated or missing object and skips none,
    // so its entries follow the links. An outline it cannot read, or with an
    // item that is no bookmark of its own, is replaced.
    let stored = root.and_then(|root| {
        let first = document.stored_object(root)?.as_dict().ok()?.get(b"First");
        let items = normalize_bookmark_entries(
            &read_pdf_outline(document, true).ok()?,
            bookmarks.total_pages,
            &bookmarks.untitled_label,
        );
        let (first, mut old) = (first.ok()?.as_reference().ok(), Vec::new());
        let siblings = collect_outline(document, &page_resolver, &items, first, &mut old).ok()?;
        let whole = !old.is_empty() && old.iter().all(|item| item.id.is_some());
        whole.then_some((root, old, siblings))
    });
    let (root, old, old_siblings) = stored.unwrap_or_else(|| {
        let root = document.add_object(dictionary! {"Type" => "Outlines"});
        (root, Vec::new(), Vec::new())
    });
    let found = match_outline(&old, &new);
    let level = write_outline(document, &old, new, &found, &siblings, root)?;
    let mut entries: Vec<(&[u8], _)> = vec![
        (b"First", level.first.map(Object::Reference)),
        (b"Last", level.last.map(Object::Reference)),
    ];
    if visible_count(&old, &old_siblings) != level.visible_count {
        entries.push((b"Count", Some(level.visible_count.into())));
    }
    set_entries(document, root, entries)?;
    set_entries(document, catalog_id, vec![(b"Outlines", Some(root.into()))])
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
    items: Vec<OutlineItem>,
    siblings: &[usize],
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
    let tree = write_outline(document, &[], items, &[], siblings, parent_id)?;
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
    document
        .dictionary_mut(parent_id)?
        .set("Last", Object::Reference(last));
    for ancestor_id in ancestor_ids.into_iter().rev() {
        let ancestor = document.dictionary_mut(ancestor_id)?;
        add_outline_visible_count(ancestor, tree.visible_count);
        // Nothing above a folded branch shows what was added to it.
        if ancestor.get(b"Count")?.as_i64()? < 0 {
            break;
        }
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
