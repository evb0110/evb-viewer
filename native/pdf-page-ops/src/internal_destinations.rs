use super::*;
use crate::catalog::{CATALOG_WALK_DEPTH_LIMIT, CATALOG_WALK_NODE_LIMIT};
use crate::outline::Node;
use crate::split_pages::PdfMatrix;

const MAX_NAME_TREE_DEPTH: usize = 32;
const PDF_REFERENCE_LIMIT: usize = 128;

/// Safely dereferences an indirect object chain within `PDF_REFERENCE_LIMIT`,
/// returning `None` on dangling references, reference cycles, or chains past
/// the dereference ceiling.
pub(crate) fn deref_local<'a>(source: &'a Document, mut object: &'a Object) -> Option<&'a Object> {
    let mut seen = HashSet::new();
    for _ in 0..PDF_REFERENCE_LIMIT {
        let Ok(id) = object.as_reference() else {
            return Some(object);
        };
        if !seen.insert(id) {
            return None;
        }
        object = source.objects.get(&id)?;
    }
    None
}

/// Safely dereferences `object`, returning the terminal indirect `ObjectId`
/// (if any) together with the resolved value.
pub(crate) fn deref_local_with_id<'a>(
    source: &'a Document,
    mut object: &'a Object,
) -> Option<(Option<ObjectId>, &'a Object)> {
    let mut current_id = None;
    let mut seen = HashSet::new();
    for _ in 0..PDF_REFERENCE_LIMIT {
        let Ok(id) = object.as_reference() else {
            return Some((current_id, object));
        };
        if !seen.insert(id) {
            return None;
        }
        object = source.objects.get(&id)?;
        current_id = Some(id);
    }
    None
}

/// What a destination shows of its page. An axis it leaves open is `None`, and
/// `bounding` views fit the page's contents rather than the page.
#[derive(Clone, Copy, Debug)]
pub(crate) enum DestinationView {
    Xyz {
        left: Option<f64>,
        top: Option<f64>,
        zoom: Option<f64>,
    },
    Fit {
        bounding: bool,
    },
    FitH {
        top: Option<f64>,
        bounding: bool,
    },
    FitV {
        left: Option<f64>,
        bounding: bool,
    },
    FitR(PdfRect),
}

impl DestinationView {
    /// Reads the view of an explicit destination. A link opens its page even when
    /// its view is incomplete, so an operand that is missing or unreadable leaves
    /// its axis open and a view that names nothing keeps the reader's own.
    fn read(source: &Document, array: &[Object]) -> Self {
        let number = |index: usize| {
            object_to_f64(deref_local(source, array.get(index)?)?)
                .ok()
                .filter(|value| value.is_finite())
        };
        let corners = || {
            Some(PdfRect {
                x1: number(2)?,
                y1: number(3)?,
                x2: number(4)?,
                y2: number(5)?,
            })
        };
        let mode = array
            .get(1)
            .and_then(|mode| deref_local(source, mode)?.as_name().ok());
        let open = Self::Xyz {
            left: None,
            top: None,
            zoom: None,
        };
        match mode.unwrap_or_default() {
            b"XYZ" => Self::Xyz {
                left: number(2),
                top: number(3),
                zoom: number(4),
            },
            mode @ (b"Fit" | b"FitB") => Self::Fit {
                bounding: mode == b"FitB",
            },
            mode @ (b"FitH" | b"FitBH") => Self::FitH {
                top: number(2),
                bounding: mode == b"FitBH",
            },
            mode @ (b"FitV" | b"FitBV") => Self::FitV {
                left: number(2),
                bounding: mode == b"FitBV",
            },
            b"FitR" => corners().map_or(open, Self::FitR),
            _ => open,
        }
    }

    /// The place the view points at: its corner, its line, or a rectangle's centre.
    pub(crate) fn point(self) -> (Option<f64>, Option<f64>) {
        match self {
            Self::Xyz { left, top, .. } => (left, top),
            Self::FitH { top, .. } => (None, top),
            Self::FitV { left, .. } => (left, None),
            Self::FitR(r) => (Some((r.x1 + r.x2) / 2.0), Some((r.y1 + r.y2) / 2.0)),
            Self::Fit { .. } => (None, None),
        }
    }

    /// The same view after its page's contents move by `matrix`, or `None` when
    /// the matrix turns its line into one that no view can name.
    fn moved(self, matrix: [f64; 6]) -> Option<Self> {
        let (left, top) = moved_point(matrix, self.point());
        Some(match self {
            Self::Xyz { zoom, .. } => {
                if left.is_none() && top.is_none() && self.point() != (None, None) {
                    return None;
                }
                Self::Xyz { left, top, zoom }
            }
            Self::FitH { bounding, .. } if matrix[1] == 0.0 => Self::FitH { top, bounding },
            Self::FitH { bounding, .. } if matrix[0] == 0.0 => Self::FitV { left, bounding },
            Self::FitV { bounding, .. } if matrix[2] == 0.0 => Self::FitV { left, bounding },
            Self::FitV { bounding, .. } if matrix[3] == 0.0 => Self::FitH { top, bounding },
            Self::FitH { .. } | Self::FitV { .. } => return None,
            Self::FitR(rect) => Self::FitR(PdfMatrix::from_values(matrix).bounds(rect)),
            Self::Fit { .. } => self,
        })
    }
}

/// Moves a point with open axes. An axis stays open when it depends on an open one.
fn moved_point(
    [a, b, c, d, e, f]: [f64; 6],
    (x, y): (Option<f64>, Option<f64>),
) -> (Option<f64>, Option<f64>) {
    let term = |factor: f64, coordinate: Option<f64>| {
        if factor == 0.0 {
            Some(0.0)
        } else {
            coordinate.map(|value| factor * value)
        }
    };
    let sum = |x: Option<f64>, y: Option<f64>, offset: f64| {
        Some(x? + y? + offset).filter(|value| value.is_finite())
    };
    (
        sum(term(a, x), term(c, y), e),
        sum(term(b, x), term(d, y), f),
    )
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ResolvedLocalDestination {
    pub(crate) page_id: ObjectId,
    pub(crate) view: DestinationView,
}

impl ResolvedLocalDestination {
    /// The destination as an explicit PDF array that opens `page_id`.
    pub(crate) fn to_pdf_array(self, page_id: ObjectId) -> Vec<Object> {
        let number = |value: Option<f64>| value.map_or(Object::Null, number_object);
        let name = |bounding: bool, plain: &str, bounded: &str| -> Object {
            (if bounding { bounded } else { plain }).into()
        };
        let mut out = vec![Object::Reference(page_id)];
        match self.view {
            DestinationView::Xyz { left, top, zoom } => {
                out.extend(["XYZ".into(), number(left), number(top), number(zoom)]);
            }
            DestinationView::Fit { bounding } => out.push(name(bounding, "Fit", "FitB")),
            DestinationView::FitH { top, bounding } => {
                out.extend([name(bounding, "FitH", "FitBH"), number(top)]);
            }
            DestinationView::FitV { left, bounding } => {
                out.extend([name(bounding, "FitV", "FitBV"), number(left)]);
            }
            DestinationView::FitR(r) => {
                out.push("FitR".into());
                out.extend([r.x1, r.y1, r.x2, r.y2].map(number_object));
            }
        }
        out
    }

    /// The destination after its page's contents move by `matrix`.
    pub(crate) fn moved(self, matrix: [f64; 6]) -> Option<Self> {
        let view = self.view.moved(matrix)?;
        Some(Self { view, ..self })
    }
}

/// Whole-page targets choose the first surviving output. Coordinates select
/// the first output containing the point, including repeated source pages.
pub(crate) fn split_destination_in_view(
    resolved: &ResolvedLocalDestination,
    page: &crate::overlay_sources::OverlayPage<'_>,
) -> bool {
    let point = resolved.view.point();
    if page.2.unmapped_geometry {
        return point == (None, None);
    }
    let (matrix, view) = match page.2.source_region {
        Some(region) => match validate_crop_rect(region.rect) {
            Ok(view) => (region.matrix, view),
            Err(_) => return false,
        },
        None => (page.2.matrix, page.3),
    };
    let (x, y) = moved_point(matrix, point);
    x.is_none_or(|x| x >= view.x1 && x <= view.x2) && y.is_none_or(|y| y >= view.y1 && y <= view.y2)
}

/// Moves a local destination onto the selected split output page.
pub(crate) fn remap_resolved_destination(
    resolved: &ResolvedLocalDestination,
    selected: &crate::overlay_sources::OverlayPage<'_>,
) -> Option<Object> {
    if selected.2.unmapped_geometry && resolved.view.point() != (None, None) {
        return None;
    }
    let moved = resolved.moved(selected.2.matrix)?;
    Some(Object::Array(moved.to_pdf_array(selected.1)))
}

/// The explicit destination array behind a navigation entry. A name or string
/// is a named destination: it resolves through the catalog, and a missing,
/// null, dangling, cyclic, or malformed destination yields `Ok(None)`.
pub(crate) fn resolve_destination(
    source: &Document,
    destination: &Object,
) -> Result<Option<Vec<Object>>> {
    Ok(resolve_destination_with(source, destination, |name| {
        named_destination(source, name)
    }))
}

fn resolve_destination_with(
    source: &Document,
    destination: &Object,
    named_destination: impl FnOnce(&[u8]) -> Option<Object>,
) -> Option<Vec<Object>> {
    let mut object = deref_local(source, destination)?.clone();
    if let Object::Name(name) | Object::String(name, _) = &object {
        object = named_destination(name)?;
    }
    let resolved = deref_local(source, &object)?;
    let resolved = match resolved {
        Object::Dictionary(dictionary) => deref_local(source, dictionary.get(b"D").ok()?)?,
        other => other,
    };
    resolved.as_array().ok().cloned()
}

/// A document's named destinations and ordered leaf page IDs for resolving many
/// local navigation entries under one policy.
pub(crate) struct NamedDestinations<'a> {
    source: &'a Document,
    index: std::cell::OnceCell<HashMap<Vec<u8>, Object>>,
    ordered_pages: std::cell::OnceCell<Vec<ObjectId>>,
}

impl<'a> NamedDestinations<'a> {
    pub(crate) fn new(source: &'a Document) -> Self {
        Self {
            source,
            index: std::cell::OnceCell::new(),
            ordered_pages: std::cell::OnceCell::new(),
        }
    }

    pub(crate) fn with_pages(source: &'a Document, pages: Vec<ObjectId>) -> Self {
        let ordered_pages = std::cell::OnceCell::new();
        let _ = ordered_pages.set(pages);
        Self {
            source,
            index: std::cell::OnceCell::new(),
            ordered_pages,
        }
    }

    fn ordered_pages(&self) -> &[ObjectId] {
        self.ordered_pages.get_or_init(|| {
            PageTreeResolver::validated(self.source)
                .ok()
                .and_then(|tree| tree.validated_pages().map(|pages| pages.to_vec()))
                .unwrap_or_else(|| self.source.get_pages().into_values().collect())
        })
    }

    fn lookup_named(&self, name: &[u8]) -> Option<Object> {
        let index = self.index.get_or_init(|| {
            let mut index = HashMap::new();
            index_named_destinations(self.source, &mut index);
            index
        });
        index.get(name).cloned()
    }

    /// Resolves a destination to its raw explicit array through the cached name index.
    pub(crate) fn resolve(&self, destination: &Object) -> Result<Option<Vec<Object>>> {
        Ok(resolve_destination_with(self.source, destination, |name| {
            self.lookup_named(name)
        }))
    }

    /// Resolves the first element of a local destination array to a source page
    /// `ObjectId`, accepting either an indirect page reference or a 0-based
    /// nonnegative integer ordinal into the source's ordered leaf pages.
    fn resolve_local_page_target(&self, target: &Object) -> Option<ObjectId> {
        match target {
            Object::Reference(id) => Some(*id),
            Object::Integer(ordinal) if *ordinal >= 0 => {
                let index = usize::try_from(*ordinal).ok()?;
                self.ordered_pages().get(index).copied()
            }
            _ => None,
        }
    }

    /// Resolves a local destination to its page and what it shows of it.
    pub(crate) fn resolve_local(&self, destination: &Object) -> Option<ResolvedLocalDestination> {
        let array =
            resolve_destination_with(self.source, destination, |name| self.lookup_named(name))?;
        self.resolve_explicit(&array)
    }

    pub(crate) fn resolve_explicit(&self, array: &[Object]) -> Option<ResolvedLocalDestination> {
        Some(ResolvedLocalDestination {
            page_id: self.resolve_local_page_target(array.first()?)?,
            view: DestinationView::read(self.source, array),
        })
    }

    /// Remaps a local destination for identity-geometry page-structure edits
    /// (extract, delete, reorder, insert, merge). When `expand_names` is false
    /// (primary catalog), a named destination targeting a retained page keeps
    /// its name; when `expand_names` is true (imported source or catalog name
    /// table), it expands to an explicit `[output_page /Mode ...]` array.
    pub(crate) fn remap_local_subset(
        &self,
        destination: &Object,
        output_page: &impl Fn(ObjectId) -> Option<ObjectId>,
        expand_names: bool,
    ) -> Option<Object> {
        let deref_dest = deref_local(self.source, destination)?;
        let is_named = matches!(deref_dest, Object::Name(_) | Object::String(_, _));
        let array =
            resolve_destination_with(self.source, destination, |name| self.lookup_named(name))?;
        let source_page_id = self.resolve_local_page_target(array.first()?)?;
        let out_page_id = output_page(source_page_id)?;
        if is_named && !expand_names {
            return Some(deref_dest.clone());
        }
        // The page is what the link opens, and geometry does not change here, so
        // an incomplete or overlong view stays as written, as the reader accepts it.
        let mut out = Vec::with_capacity(array.len());
        out.push(Object::Reference(out_page_id));
        out.extend(
            array[1..]
                .iter()
                .map(|operand| match deref_local(self.source, operand) {
                    Some(value @ (Object::Name(_) | Object::Integer(_) | Object::Real(_))) => {
                        value.clone()
                    }
                    _ => Object::Null,
                }),
        );
        Some(Object::Array(out))
    }
}

fn index_named_destinations(source: &Document, index: &mut HashMap<Vec<u8>, Object>) {
    let Ok(catalog) = source.catalog() else {
        return;
    };
    if let Some(dests) = catalog
        .get(b"Dests")
        .ok()
        .and_then(|dests| deref_local(source, dests))
        .and_then(|dests| dests.as_dict().ok())
    {
        for (name, value) in dests.iter() {
            index.entry(name.clone()).or_insert_with(|| value.clone());
        }
    }
    let Some(tree) = catalog
        .get(b"Names")
        .ok()
        .and_then(|names| deref_local(source, names))
        .and_then(|names| names.as_dict().ok())
        .and_then(|names| names.get(b"Dests").ok())
    else {
        return;
    };
    let mut visited = HashSet::new();
    let mut visited_nodes = 0usize;
    let mut stack = vec![(tree, 0usize)];
    while let Some((node_obj, depth)) = stack.pop() {
        if depth > MAX_NAME_TREE_DEPTH || visited_nodes >= CATALOG_WALK_NODE_LIMIT {
            continue;
        }
        visited_nodes += 1;
        let Some((node_id, node_val)) = deref_local_with_id(source, node_obj) else {
            continue;
        };
        if let Some(id) = node_id {
            if !visited.insert(id) {
                continue;
            }
        }
        let Ok(node) = node_val.as_dict() else {
            continue;
        };
        if let Some(names) = node
            .get(b"Names")
            .ok()
            .and_then(|names| deref_local(source, names))
            .and_then(|names| names.as_array().ok())
        {
            for pair in names.chunks_exact(2) {
                if let Some(key) = deref_local(source, &pair[0]).and_then(|k| k.as_str().ok()) {
                    index.entry(key.to_vec()).or_insert_with(|| pair[1].clone());
                }
            }
        }
        if let Some(kids) = node
            .get(b"Kids")
            .ok()
            .and_then(|kids| deref_local(source, kids))
            .and_then(|kids| kids.as_array().ok())
        {
            for kid in kids.iter().rev() {
                stack.push((kid, depth + 1));
            }
        }
    }
}

/// The catalog's legacy /Dests dictionary first, then the /Names /Dests tree.
fn named_destination(source: &Document, name: &[u8]) -> Option<Object> {
    let catalog = source.catalog().ok()?;
    if let Some(value) = catalog
        .get(b"Dests")
        .ok()
        .and_then(|dests| deref_local(source, dests))
        .and_then(|dests| dests.as_dict().ok())
        .and_then(|dests| dests.get(name).ok())
    {
        return Some(value.clone());
    }
    let tree = catalog
        .get(b"Names")
        .ok()
        .and_then(|names| deref_local(source, names))
        .and_then(|names| names.as_dict().ok())
        .and_then(|names| names.get(b"Dests").ok())?;
    let mut visited = HashSet::new();
    let mut visited_nodes = 0usize;
    let mut stack = vec![(tree, 0usize)];
    while let Some((node_obj, depth)) = stack.pop() {
        if depth > MAX_NAME_TREE_DEPTH || visited_nodes >= CATALOG_WALK_NODE_LIMIT {
            continue;
        }
        visited_nodes += 1;
        let Some((node_id, node_val)) = deref_local_with_id(source, node_obj) else {
            continue;
        };
        if let Some(id) = node_id {
            if !visited.insert(id) {
                continue;
            }
        }
        let Ok(node) = node_val.as_dict() else {
            continue;
        };
        if let Some(names) = node
            .get(b"Names")
            .ok()
            .and_then(|names| deref_local(source, names))
            .and_then(|names| names.as_array().ok())
        {
            for pair in names.chunks_exact(2) {
                if deref_local(source, &pair[0])
                    .and_then(|k| k.as_str().ok())
                    .is_some_and(|key| key == name)
                {
                    return Some(pair[1].clone());
                }
            }
        }
        if let Some(kids) = node
            .get(b"Kids")
            .ok()
            .and_then(|kids| deref_local(source, kids))
            .and_then(|kids| kids.as_array().ok())
        {
            for kid in kids.iter().rev() {
                stack.push((kid, depth + 1));
            }
        }
    }
    None
}

/// Collects a `/Names /Dests` name tree in document order, remapping each
/// destination through `remap_dest`.
pub(crate) fn collect_remapped_name_tree_dests(
    source: &Document,
    tree: &Object,
    remap_dest: &mut impl FnMut(&Object) -> Result<Option<Object>>,
) -> Result<Vec<Object>> {
    let mut pairs = Vec::new();
    walk_name_tree(source, tree, &mut |key, destination| {
        if pairs.len() >= MAX_COLLECTION_ITEMS * 2 {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                "Destination name tree exceeds catalog entry limit",
            ));
        }
        if let Some(destination) = remap_dest(destination)? {
            pairs.extend([key.clone(), destination]);
        }
        Ok(())
    })?;
    Ok(pairs)
}

/// Visits the entries of a name tree in document order as (name, value),
/// skipping malformed or cyclic branches while still enforcing the catalog
/// traversal limits. Returns whether nothing had to be skipped.
pub(crate) fn walk_name_tree<'a>(
    source: &'a Document,
    tree: &'a Object,
    visit: &mut impl FnMut(&'a Object, &'a Object) -> Result<()>,
) -> Result<bool> {
    let mut whole = true;
    let mut visited = HashSet::new();
    let mut visited_nodes = 0usize;
    let mut stack = vec![(tree, 0usize)];
    while let Some((node_obj, depth)) = stack.pop() {
        if depth >= CATALOG_WALK_DEPTH_LIMIT || visited_nodes >= CATALOG_WALK_NODE_LIMIT {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                "Name tree exceeds catalog traversal limits",
            ));
        }
        visited_nodes += 1;
        let node = deref_local_with_id(source, node_obj)
            .filter(|(id, _)| id.is_none_or(|id| visited.insert(id)))
            .and_then(|(_, node)| node.as_dict().ok());
        let Some(node) = node else {
            whole = false;
            continue;
        };
        let mut array = |key: &[u8]| -> &'a [Object] {
            let Ok(value) = node.get(key) else {
                return &[];
            };
            let items = deref_local(source, value).and_then(|value| value.as_array().ok());
            whole &= items.is_some();
            items.map_or(&[], Vec::as_slice)
        };
        let (names, kids) = (array(b"Names"), array(b"Kids"));
        whole &= names.len() % 2 == 0;
        for pair in names.chunks_exact(2) {
            match deref_local(source, &pair[0]) {
                Some(key @ Object::String(_, _)) => visit(key, &pair[1])?,
                _ => whole = false,
            }
        }
        for kid in kids.iter().rev() {
            stack.push((kid, depth + 1));
        }
    }
    Ok(whole)
}

/// Shared action-chain remapper for `/A`, `/AA`, and `/OpenAction`.
///
/// - Only local `GoTo` actions have `/D` remapped (and stale `/SD` removed).
///   `GoToR`, `URI`, `Named`, `Launch`, etc. keep their payloads verbatim.
/// - Active-path cycle tracking cuts back-edges without blocking shared acyclic
///   actions from appearing multiple times.
/// - A broken root action returns `Ok(None)` together with its dormant `/Next`
///   so an external successor never becomes the trigger.
/// - Inside a surviving root, a broken `/Next` sub-action is omitted and its
///   independently valid successors are spliced into the parent's `/Next` list
///   at the same position.
pub(crate) fn remap_action_root(
    source: &Document,
    object: &Object,
    remap_dest: &mut impl FnMut(&Object) -> Result<Option<Object>>,
    clone_value: &mut impl FnMut(&Object) -> Result<Object>,
) -> Result<Option<Object>> {
    let mut active = HashSet::new();
    let mut visited = 0usize;
    let mut results = remap_action_node(
        source,
        object,
        remap_dest,
        clone_value,
        true,
        &mut active,
        &mut visited,
        0,
    )?;
    Ok(results.pop())
}

/// Shared `/OpenAction` remapper: dispatches action dictionaries through
/// `remap_action_root` and destination arrays/names/strings through `remap_dest`.
pub(crate) fn remap_open_action(
    source: &Document,
    object: &Object,
    remap_dest: &mut impl FnMut(&Object) -> Result<Option<Object>>,
    clone_value: &mut impl FnMut(&Object) -> Result<Object>,
) -> Result<Option<Object>> {
    let Some(resolved) = deref_local(source, object) else {
        return Ok(None);
    };
    if resolved.is_null() {
        return Ok(None);
    }
    if matches!(resolved, Object::Dictionary(_)) {
        remap_action_root(source, object, remap_dest, clone_value)
    } else {
        remap_dest(object)
    }
}

#[allow(clippy::too_many_arguments)]
fn remap_action_node(
    source: &Document,
    object: &Object,
    remap_dest: &mut impl FnMut(&Object) -> Result<Option<Object>>,
    clone_value: &mut impl FnMut(&Object) -> Result<Object>,
    is_root: bool,
    active: &mut HashSet<ObjectId>,
    visited: &mut usize,
    depth: usize,
) -> Result<Vec<Object>> {
    if depth >= CATALOG_WALK_DEPTH_LIMIT || *visited >= CATALOG_WALK_NODE_LIMIT {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            "PDF action chain exceeds catalog traversal limits",
        ));
    }
    *visited += 1;

    let mut entered = Vec::new();
    let mut current = object;
    let resolved = loop {
        match current {
            Object::Reference(id) => {
                if entered.len() >= PDF_REFERENCE_LIMIT || !active.insert(*id) {
                    for entered_id in entered {
                        active.remove(&entered_id);
                    }
                    return Ok(Vec::new());
                }
                entered.push(*id);
                let Some(next) = source.objects.get(id) else {
                    for entered_id in entered {
                        active.remove(&entered_id);
                    }
                    return Ok(Vec::new());
                };
                current = next;
            }
            other => break other,
        }
    };

    let result = (|| -> Result<Vec<Object>> {
        let Ok(src_action) = resolved.as_dict() else {
            return Ok(Vec::new());
        };
        let action_kind = src_action
            .get(b"S")
            .ok()
            .and_then(|kind| deref_local(source, kind))
            .and_then(|kind| kind.as_name().ok());
        let built = match action_kind {
            Some(b"GoTo") => {
                let remapped_dest = match src_action.get(b"D") {
                    Ok(dest) => remap_dest(dest)?,
                    Err(_) => None,
                };
                match remapped_dest {
                    Some(dest) => {
                        let mut dict = Dictionary::new();
                        for (key, value) in src_action.iter() {
                            if matches!(key.as_slice(), b"D" | b"SD" | b"Next") {
                                continue;
                            }
                            dict.set(key.clone(), clone_value(value)?);
                        }
                        dict.set("D", dest);
                        Some(dict)
                    }
                    None => None,
                }
            }
            Some(_) => {
                let mut dict = Dictionary::new();
                for (key, value) in src_action.iter() {
                    if key.as_slice() == b"Next" {
                        continue;
                    }
                    dict.set(key.clone(), clone_value(value)?);
                }
                Some(dict)
            }
            None => None,
        };

        // A broken root action removes /A or /OpenAction together with its
        // dormant /Next so an external successor never becomes the trigger.
        if is_root && built.is_none() {
            return Ok(Vec::new());
        }

        let mut next_actions = Vec::new();
        if let Ok(next_obj) = src_action.get(b"Next") {
            match deref_local(source, next_obj) {
                Some(Object::Array(items)) => {
                    for item in items {
                        next_actions.extend(remap_action_node(
                            source,
                            item,
                            remap_dest,
                            clone_value,
                            false,
                            active,
                            visited,
                            depth + 1,
                        )?);
                    }
                }
                Some(_) => {
                    next_actions.extend(remap_action_node(
                        source,
                        next_obj,
                        remap_dest,
                        clone_value,
                        false,
                        active,
                        visited,
                        depth + 1,
                    )?);
                }
                None => {}
            }
        }

        if let Some(mut dict) = built {
            match next_actions.len() {
                0 => {}
                1 => dict.set("Next", next_actions.pop().unwrap()),
                _ => dict.set("Next", Object::Array(next_actions)),
            }
            Ok(vec![Object::Dictionary(dict)])
        } else {
            // Inside a surviving root, omit the broken sub-action and splice
            // its independently valid successors into the parent's /Next list.
            Ok(next_actions)
        }
    })();

    for entered_id in entered {
        active.remove(&entered_id);
    }
    result
}

pub(crate) struct RemappedOutlineTree {
    pub(crate) root: Dictionary,
    pub(crate) root_source_id: Option<ObjectId>,
    pub(crate) nodes: Vec<Node<Dictionary>>,
    pub(crate) root_children: Vec<usize>,
}

/// Iteratively walks an outline root along accepted `/First`/`/Next` edges,
/// cutting repeated, missing, and malformed edges while preserving titled items
/// and valid siblings.
pub(crate) fn collect_remapped_outline(
    source: &Document,
    root: &Object,
    remap_dest: &mut impl FnMut(&Object) -> Result<Option<Object>>,
    retained: impl Fn(ObjectId) -> Option<ObjectId>,
    promotes_children: impl Fn(&Dictionary) -> bool,
) -> Result<Option<RemappedOutlineTree>> {
    let Some((root_id, root_val)) = deref_local_with_id(source, root) else {
        return Ok(None);
    };
    let Ok(root_dict) = root_val.as_dict() else {
        return Ok(None);
    };
    // Private fields are optional. Reject the entire field at a broken edge,
    // or if it would bring back even an indirect part of a removed page.
    let excluded = std::cell::OnceCell::new();
    let safe = |value: &Object| {
        let descend = |object: &Object| {
            if let Object::Reference(id) = object {
                if retained(*id) == Some(*id) {
                    return Ok(false);
                }
                let removed = excluded.get_or_init(|| {
                    let pages = source
                        .get_pages()
                        .into_values()
                        .filter(|id| retained(*id).is_none());
                    crate::resource_pruning::objects_reached_by_pages(source, pages)
                });
                if removed.contains(id) || !source.get_object(*id).is_ok_and(|v| !v.is_null()) {
                    return Err("Excluded outline reference".into());
                }
            }
            if let Ok(dict) = object.as_dict() {
                let name = |key: &[u8]| dict.get_deref(key, source).and_then(Object::as_name).ok();
                if matches!(
                    name(b"Type"),
                    Some(b"Page" | b"Pages" | b"Catalog" | b"StructElem")
                ) || matches!(name(b"Subtype"), Some(b"Widget" | b"Link"))
                {
                    return Err("Foreign outline graph".into());
                }
            }
            Ok(true)
        };
        crate::catalog::walk_catalog(
            source,
            [value],
            CATALOG_WALK_DEPTH_LIMIT,
            CATALOG_WALK_NODE_LIMIT,
            descend,
        )
        .is_ok()
    };
    let fields = |item: &Dictionary, root: bool| {
        let mut dict = Dictionary::new();
        for (key, value) in item.iter() {
            match key.as_slice() {
                b"First" | b"Last" | b"Count" | b"Parent" | b"Next" | b"Prev" | b"A" | b"Dest" => {
                    continue
                }
                b"Type" | b"SE" if root => continue,
                b"Title" | b"C" | b"F" | b"SE" if !root => (),
                _ if !safe(value) => continue,
                _ => (),
            }
            dict.set(key.clone(), value.clone());
        }
        dict
    };
    let mut visited = HashSet::new();
    if let Some(id) = root_id {
        visited.insert(id);
    }
    let visit_limit = CATALOG_WALK_NODE_LIMIT + visited.len();
    let mut nodes: Vec<Node<Dictionary>> = Vec::new();
    let mut root_children: Vec<usize> = Vec::new();
    let mut stack: Vec<(Option<usize>, Object, usize)> = match root_dict.get(b"First") {
        Ok(first_top) => vec![(None, first_top.clone(), 0)],
        Err(_) => Vec::new(),
    };

    while let Some((parent_idx, mut cur_obj, depth)) = stack.pop() {
        if depth >= CATALOG_WALK_DEPTH_LIMIT {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                "PDF outlines exceed catalog depth limit",
            ));
        }
        loop {
            let Some((Some(id), Object::Dictionary(node))) = deref_local_with_id(source, &cur_obj)
            else {
                break;
            };
            if !visited.insert(id) {
                // Cut cyclic or repeated edge cleanly.
                break;
            }
            if visited.len() > visit_limit {
                return Err(domain_error(
                    NativeErrorCode::TooLarge,
                    "PDF outlines exceed catalog node limit",
                ));
            }

            if promotes_children(node) {
                // Splice the children here, before the next sibling, in source order.
                if let Ok(next) = node.get(b"Next") {
                    stack.push((parent_idx, next.clone(), depth));
                }
                if let Ok(child) = node.get(b"First") {
                    stack.push((parent_idx, child.clone(), depth + 1));
                }
                break;
            }
            let mut dict = fields(node, false);
            if let Ok(dest) = node.get(b"Dest") {
                if let Some(remapped) = remap_dest(dest)? {
                    dict.set("Dest", remapped);
                }
            }
            if let Ok(action) = node.get(b"A") {
                if let Some(remapped) =
                    remap_action_root(source, action, remap_dest, &mut |v| Ok(v.clone()))?
                {
                    dict.set("A", remapped);
                }
            }
            let node_idx = nodes.len();
            nodes.push(Node {
                id: Some(id),
                entry: dict,
                open: crate::outline::is_open(source, node),
                children: Vec::new(),
            });
            match parent_idx {
                Some(parent) => nodes[parent].children.push(node_idx),
                None => root_children.push(node_idx),
            }
            if let Ok(first_child) = node.get(b"First") {
                stack.push((Some(node_idx), first_child.clone(), depth + 1));
            }
            match node.get(b"Next") {
                Ok(next) => cur_obj = next.clone(),
                Err(_) => break,
            }
        }
    }

    Ok(Some(RemappedOutlineTree {
        root: fields(root_dict, true),
        root_source_id: root_id,
        nodes,
        root_children,
    }))
}
