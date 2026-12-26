use super::*;
use crate::catalog::{CATALOG_WALK_DEPTH_LIMIT, CATALOG_WALK_NODE_LIMIT};
use crate::split_pages::PdfMatrix;
use lopdf::dictionary;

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

#[derive(Clone, Debug)]
pub(crate) enum ResolvedDestinationMode {
    Xyz {
        left: Option<f64>,
        top: Option<f64>,
        zoom: Option<f64>,
    },
    Fit,
    FitH(Option<f64>),
    FitV(Option<f64>),
    FitR {
        left: f64,
        bottom: f64,
        right: f64,
        top: f64,
        anchor: (f64, Option<f64>),
    },
    FitB,
    FitBH(Option<f64>),
    FitBV(Option<f64>),
}

#[derive(Clone, Debug)]
pub(crate) struct ResolvedLocalDestination {
    pub(crate) page_id: ObjectId,
    pub(crate) mode: ResolvedDestinationMode,
}

impl ResolvedLocalDestination {
    /// Converts this validated local destination into an explicit PDF array
    /// targeting `output_page_id` with identity geometry.
    pub(crate) fn to_pdf_array(&self, output_page_id: ObjectId) -> Vec<Object> {
        let nullable = |value: Option<f64>| match value {
            Some(v) => number_object(v),
            None => Object::Null,
        };
        let mut out = vec![Object::Reference(output_page_id)];
        match self.mode {
            ResolvedDestinationMode::Xyz { left, top, zoom } => {
                out.extend(["XYZ".into(), nullable(left), nullable(top), nullable(zoom)]);
            }
            ResolvedDestinationMode::Fit => out.push("Fit".into()),
            ResolvedDestinationMode::FitH(top) => out.extend(["FitH".into(), nullable(top)]),
            ResolvedDestinationMode::FitV(left) => out.extend(["FitV".into(), nullable(left)]),
            ResolvedDestinationMode::FitR {
                left,
                bottom,
                right,
                top,
                ..
            } => out.extend([
                "FitR".into(),
                number_object(left),
                number_object(bottom),
                number_object(right),
                number_object(top),
            ]),
            ResolvedDestinationMode::FitB => out.push("FitB".into()),
            ResolvedDestinationMode::FitBH(top) => out.extend(["FitBH".into(), nullable(top)]),
            ResolvedDestinationMode::FitBV(left) => out.extend(["FitBV".into(), nullable(left)]),
        }
        out
    }
}

fn parse_nullable_coordinate(source: &Document, object: &Object) -> Option<Option<f64>> {
    let resolved = deref_local(source, object)?;
    if resolved.is_null() {
        return Some(None);
    }
    let value = f64::from(resolved.as_float().ok()?);
    value.is_finite().then_some(Some(value))
}

fn parse_destination_mode(
    source: &Document,
    page_id: ObjectId,
    array: &[Object],
) -> Option<ResolvedDestinationMode> {
    if array.len() == 1 {
        return Some(ResolvedDestinationMode::Fit);
    }
    let mode = deref_local(source, array.get(1)?)?.as_name().ok()?;
    let mut operands = array[2..].iter();
    let mut optional = || {
        operands
            .next()
            .map_or(Some(None), |item| parse_nullable_coordinate(source, item))
    };
    let result = match mode {
        b"XYZ" => ResolvedDestinationMode::Xyz {
            left: optional()?,
            top: optional()?,
            zoom: optional()?,
        },
        b"Fit" => ResolvedDestinationMode::Fit,
        b"FitB" => ResolvedDestinationMode::FitB,
        b"FitH" => ResolvedDestinationMode::FitH(optional()?),
        b"FitBH" => ResolvedDestinationMode::FitBH(optional()?),
        b"FitV" => ResolvedDestinationMode::FitV(optional()?),
        b"FitBV" => ResolvedDestinationMode::FitBV(optional()?),
        b"FitR" if array.len() == 2 => ResolvedDestinationMode::Fit,
        b"FitR" => {
            // Only omitted edges can be recovered. Explicit nulls are invalid in a rectangle.
            let left = parse_nullable_coordinate(source, operands.next()?)??;
            let visible = if array.len() < 6 {
                Some(crate::ocr_layer::visibility::resolve_visible_page_rect(
                    source, page_id,
                )?)
            } else {
                None
            };
            let mut edge = |fallback: fn(PdfRect) -> f64| match operands.next() {
                Some(item) => parse_nullable_coordinate(source, item)?,
                None => visible.map(fallback),
            };
            let bottom = edge(|rect| rect.y1)?;
            let right = edge(|rect| rect.x2)?;
            let top = edge(|rect| rect.y2)?;
            // Recovered edges complete the output rectangle but must not steer the split.
            let x = if array.len() >= 5 {
                (left + right) / 2.0
            } else {
                left
            };
            let y = match array.len() {
                3 => None,
                4 | 5 => Some(bottom),
                _ => Some((bottom + top) / 2.0),
            };
            ResolvedDestinationMode::FitR {
                left,
                bottom,
                right,
                top,
                anchor: (x, y),
            }
        }
        _ => return None,
    };
    // Some writers pad destinations with extra numbers or nulls.
    for item in operands {
        parse_nullable_coordinate(source, item)?;
    }
    Some(result)
}

/// Whole-page targets choose the first surviving output. Coordinates select
/// the first output containing the point, including repeated source pages.
pub(crate) fn split_destination_in_view(
    resolved: &ResolvedLocalDestination,
    page: &crate::overlay_sources::OverlayPage<'_>,
) -> bool {
    let (x, y) = match resolved.mode {
        ResolvedDestinationMode::Xyz { left, top, .. } => (left, top),
        ResolvedDestinationMode::FitH(top) | ResolvedDestinationMode::FitBH(top) => (None, top),
        ResolvedDestinationMode::FitV(left) | ResolvedDestinationMode::FitBV(left) => (left, None),
        ResolvedDestinationMode::FitR { anchor: (x, y), .. } => (Some(x), y),
        ResolvedDestinationMode::Fit | ResolvedDestinationMode::FitB => (None, None),
    };
    if page.2.unmapped_geometry {
        return x.is_none() && y.is_none();
    }
    let (matrix, view) = match page.2.source_region {
        Some(region) => match validate_crop_rect(region.rect) {
            Ok(view) => (region.matrix, view),
            Err(_) => return false,
        },
        None => (page.2.matrix, page.3),
    };
    let term = |factor: f64, coordinate: Option<f64>| {
        if factor == 0.0 {
            Some(0.0)
        } else {
            coordinate.map(|value| factor * value)
        }
    };
    let tx = term(matrix[0], x)
        .zip(term(matrix[2], y))
        .map(|(a, b)| a + b + matrix[4]);
    let ty = term(matrix[1], x)
        .zip(term(matrix[3], y))
        .map(|(a, b)| a + b + matrix[5]);
    tx.is_none_or(|x| x >= view.x1 && x <= view.x2)
        && ty.is_none_or(|y| y >= view.y1 && y <= view.y2)
}

/// Transforms a validated local destination onto the selected split output page.
pub(crate) fn remap_resolved_destination(
    resolved: &ResolvedLocalDestination,
    selected: &crate::overlay_sources::OverlayPage<'_>,
) -> Option<Object> {
    let (point, has_coordinates) = match resolved.mode {
        ResolvedDestinationMode::Xyz { left, top, .. } => {
            ([left, top], left.is_some() || top.is_some())
        }
        ResolvedDestinationMode::FitH(top) | ResolvedDestinationMode::FitBH(top) => {
            ([None, top], top.is_some())
        }
        ResolvedDestinationMode::FitV(left) | ResolvedDestinationMode::FitBV(left) => {
            ([left, None], left.is_some())
        }
        ResolvedDestinationMode::FitR { .. } => ([None, None], true),
        ResolvedDestinationMode::Fit | ResolvedDestinationMode::FitB => ([None, None], false),
    };
    if selected.2.unmapped_geometry && has_coordinates {
        return None;
    }
    let matrix = selected.2.matrix;
    let term = |factor: f64, value: Option<f64>| {
        if factor == 0.0 {
            Some(0.0)
        } else {
            value.map(|value| factor * value)
        }
    };
    let x = term(matrix[0], point[0])
        .zip(term(matrix[2], point[1]))
        .map(|(a, b)| a + b + matrix[4]);
    let y = term(matrix[1], point[0])
        .zip(term(matrix[3], point[1]))
        .map(|(a, b)| a + b + matrix[5]);
    let nullable = |value: Option<f64>| -> Option<Object> {
        match value {
            Some(value) if value.is_finite() => Some(number_object(value)),
            Some(_) => None,
            None => Some(Object::Null),
        }
    };
    let mut values = match resolved.mode {
        ResolvedDestinationMode::Xyz { zoom, .. } => {
            if point.iter().any(Option::is_some) && x.is_none() && y.is_none() {
                return None;
            }
            vec!["XYZ".into(), nullable(x)?, nullable(y)?, nullable(zoom)?]
        }
        ResolvedDestinationMode::FitH(_) | ResolvedDestinationMode::FitBH(_) => {
            let is_bounding = matches!(resolved.mode, ResolvedDestinationMode::FitBH(_));
            if matrix[1] == 0.0 {
                vec![
                    Object::Name(if is_bounding {
                        b"FitBH".to_vec()
                    } else {
                        b"FitH".to_vec()
                    }),
                    nullable(y)?,
                ]
            } else if matrix[0] == 0.0 {
                vec![
                    Object::Name(if is_bounding {
                        b"FitBV".to_vec()
                    } else {
                        b"FitV".to_vec()
                    }),
                    nullable(x)?,
                ]
            } else {
                return None;
            }
        }
        ResolvedDestinationMode::FitV(_) | ResolvedDestinationMode::FitBV(_) => {
            let is_bounding = matches!(resolved.mode, ResolvedDestinationMode::FitBV(_));
            if matrix[2] == 0.0 {
                vec![
                    Object::Name(if is_bounding {
                        b"FitBV".to_vec()
                    } else {
                        b"FitV".to_vec()
                    }),
                    nullable(x)?,
                ]
            } else if matrix[3] == 0.0 {
                vec![
                    Object::Name(if is_bounding {
                        b"FitBH".to_vec()
                    } else {
                        b"FitH".to_vec()
                    }),
                    nullable(y)?,
                ]
            } else {
                return None;
            }
        }
        ResolvedDestinationMode::FitR {
            left,
            bottom,
            right,
            top,
            ..
        } => {
            let rect = PdfRect {
                x1: left,
                y1: bottom,
                x2: right,
                y2: top,
            };
            let bounds = PdfMatrix::from_values(matrix).bounds(rect);
            vec![
                "FitR".into(),
                nullable(Some(bounds.x1))?,
                nullable(Some(bounds.y1))?,
                nullable(Some(bounds.x2))?,
                nullable(Some(bounds.y2))?,
            ]
        }
        ResolvedDestinationMode::Fit => vec!["Fit".into()],
        ResolvedDestinationMode::FitB => vec!["FitB".into()],
    };
    let mut destination = Vec::with_capacity(1 + values.len());
    destination.push(Object::Reference(selected.1));
    destination.append(&mut values);
    Some(Object::Array(destination))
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

    /// Resolves and strictly validates a local destination (for split geometry
    /// transforms and explicit local destination extraction).
    pub(crate) fn resolve_local(&self, destination: &Object) -> Option<ResolvedLocalDestination> {
        let array =
            resolve_destination_with(self.source, destination, |name| self.lookup_named(name))?;
        let target = array.first()?;
        let page_id = self.resolve_local_page_target(target)?;
        let mode = parse_destination_mode(self.source, page_id, &array)?;
        Some(ResolvedLocalDestination { page_id, mode })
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

/// Walks a `/Names /Dests` name tree in document order, remapping each
/// destination through `remap_dest` and skipping malformed or cyclic branches
/// while still enforcing catalog traversal and collection limits.
pub(crate) fn collect_remapped_name_tree_dests(
    source: &Document,
    tree: &Object,
    remap_dest: &mut impl FnMut(&Object) -> Result<Option<Object>>,
) -> Result<Vec<Object>> {
    let mut pairs = Vec::new();
    let mut visited = HashSet::new();
    let mut visited_nodes = 0usize;
    let mut stack = vec![(tree, 0usize)];
    while let Some((node_obj, depth)) = stack.pop() {
        if depth >= CATALOG_WALK_DEPTH_LIMIT || visited_nodes >= CATALOG_WALK_NODE_LIMIT {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                "Destination name tree exceeds catalog traversal limits",
            ));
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
                if pairs.len() >= MAX_COLLECTION_ITEMS * 2 {
                    return Err(domain_error(
                        NativeErrorCode::TooLarge,
                        "Destination name tree exceeds catalog entry limit",
                    ));
                }
                let Some(key_obj) = deref_local(source, &pair[0]) else {
                    continue;
                };
                if !matches!(key_obj, Object::String(_, _)) {
                    continue;
                }
                if let Some(destination) = remap_dest(&pair[1])? {
                    pairs.extend([key_obj.clone(), destination]);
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
    Ok(pairs)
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

/// One accepted outline node collected iteratively from a source PDF's
/// `/First`/`/Next` edges, with cycles/repeats cut and destinations/actions
/// already remapped.
pub(crate) struct RemappedOutlineNode {
    pub(crate) source_id: ObjectId,
    pub(crate) dict: Dictionary,
    pub(crate) closed: bool,
    pub(crate) children: Vec<usize>,
}

pub(crate) struct RemappedOutlineTree {
    pub(crate) root_source_id: Option<ObjectId>,
    pub(crate) nodes: Vec<RemappedOutlineNode>,
    pub(crate) root_children: Vec<usize>,
}

// Outline value keys kept from the source node. /SE is intentionally omitted
// because structure elements belong to the source document.
const OUTLINE_COPY_KEYS: [&[u8]; 3] = [b"Title", b"C", b"F"];

/// Iteratively walks an outline root along accepted `/First`/`/Next` edges,
/// cutting repeated, missing, and malformed edges while preserving titled items
/// and valid siblings.
pub(crate) fn collect_remapped_outline(
    source: &Document,
    root: &Object,
    remap_dest: &mut impl FnMut(&Object) -> Result<Option<Object>>,
    clone_value: &mut impl FnMut(&Object) -> Result<Object>,
    promotes_children: impl Fn(&Dictionary) -> bool,
) -> Result<Option<RemappedOutlineTree>> {
    let Some((root_id, root_val)) = deref_local_with_id(source, root) else {
        return Ok(None);
    };
    let Ok(root_dict) = root_val.as_dict() else {
        return Ok(None);
    };
    let mut visited = HashSet::new();
    if let Some(id) = root_id {
        visited.insert(id);
    }
    let visit_limit = CATALOG_WALK_NODE_LIMIT + visited.len();
    let mut nodes: Vec<RemappedOutlineNode> = Vec::new();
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
            let mut dict = Dictionary::new();
            for key in OUTLINE_COPY_KEYS {
                if let Ok(value) = node.get(key) {
                    dict.set(key, clone_value(value)?);
                }
            }
            if let Ok(dest) = node.get(b"Dest") {
                if let Some(remapped) = remap_dest(dest)? {
                    dict.set("Dest", remapped);
                }
            }
            if let Ok(action) = node.get(b"A") {
                if let Some(remapped) = remap_action_root(source, action, remap_dest, clone_value)?
                {
                    dict.set("A", remapped);
                }
            }
            let closed = node
                .get(b"Count")
                .ok()
                .and_then(|value| deref_local(source, value))
                .and_then(|value| value.as_i64().ok())
                .is_some_and(|count| count < 0);

            let node_idx = nodes.len();
            nodes.push(RemappedOutlineNode {
                source_id: id,
                dict,
                closed,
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
        root_source_id: root_id,
        nodes,
        root_children,
    }))
}

/// Emits one or more collected outline trees into `target`, deriving `Parent`,
/// `Prev`, `Next`, `First`, `Last`, and open/closed `Count` solely from
/// accepted children. When `reuse_source_ids` is true (split), a single tree
/// writes into its original source object IDs; when false (subset/merge), fresh
/// output object IDs are allocated and top-level lists are concatenated in order.
pub(crate) fn emit_remapped_outlines(
    target: &mut Document,
    trees: Vec<RemappedOutlineTree>,
    reuse_source_ids: bool,
) -> Option<ObjectId> {
    let mut combined_nodes: Vec<RemappedOutlineNode> = Vec::new();
    let mut combined_roots: Vec<usize> = Vec::new();
    let mut preserved_root_id: Option<ObjectId> = None;

    for tree in trees {
        if reuse_source_ids && preserved_root_id.is_none() {
            preserved_root_id = tree.root_source_id;
        }
        let base = combined_nodes.len();
        for mut node in tree.nodes {
            for child in &mut node.children {
                *child += base;
            }
            combined_nodes.push(node);
        }
        combined_roots.extend(tree.root_children.into_iter().map(|idx| idx + base));
    }

    if combined_roots.is_empty() {
        if reuse_source_ids {
            if let Some(root_id) = preserved_root_id {
                target.set_object(
                    root_id,
                    dictionary! {
                        "Type" => "Outlines",
                        "Count" => Object::Integer(0),
                    },
                );
                return Some(root_id);
            }
        }
        return None;
    }

    let root_id = preserved_root_id.unwrap_or_else(|| target.new_object_id());
    let output_ids: Vec<ObjectId> = combined_nodes
        .iter()
        .map(|node| {
            if reuse_source_ids {
                node.source_id
            } else {
                target.new_object_id()
            }
        })
        .collect();

    // Every child index is strictly greater than its parent index (parents are
    // pushed before their /First is popped), so reverse order is bottom-up.
    let mut descendant_counts = vec![0usize; combined_nodes.len()];
    for idx in (0..combined_nodes.len()).rev() {
        let mut count = 0usize;
        for &child in &combined_nodes[idx].children {
            count += 1;
            if !combined_nodes[child].closed {
                count += descendant_counts[child];
            }
        }
        descendant_counts[idx] = count;
    }

    let mut root_visible_count = 0usize;
    for &child in &combined_roots {
        root_visible_count += 1;
        if !combined_nodes[child].closed {
            root_visible_count += descendant_counts[child];
        }
    }

    // Populate Parent, Prev, Next for top-level siblings and every parent's children.
    let mut parent_ids = vec![root_id; combined_nodes.len()];
    let mut prev_ids: Vec<Option<ObjectId>> = vec![None; combined_nodes.len()];
    let mut next_ids: Vec<Option<ObjectId>> = vec![None; combined_nodes.len()];

    let mut wire_siblings = |parent: ObjectId, siblings: &[usize]| {
        for (pos, &idx) in siblings.iter().enumerate() {
            parent_ids[idx] = parent;
            if pos > 0 {
                prev_ids[idx] = Some(output_ids[siblings[pos - 1]]);
            }
            if pos + 1 < siblings.len() {
                next_ids[idx] = Some(output_ids[siblings[pos + 1]]);
            }
        }
    };
    wire_siblings(root_id, &combined_roots);
    for (idx, node) in combined_nodes.iter().enumerate() {
        if !node.children.is_empty() {
            wire_siblings(output_ids[idx], &node.children);
        }
    }

    for (idx, mut node) in combined_nodes.into_iter().enumerate() {
        node.dict.set("Parent", Object::Reference(parent_ids[idx]));
        if let Some(prev) = prev_ids[idx] {
            node.dict.set("Prev", Object::Reference(prev));
        }
        if let Some(next) = next_ids[idx] {
            node.dict.set("Next", Object::Reference(next));
        }
        if let (Some(&first), Some(&last)) = (node.children.first(), node.children.last()) {
            node.dict.set("First", Object::Reference(output_ids[first]));
            node.dict.set("Last", Object::Reference(output_ids[last]));
            let raw_count = descendant_counts[idx] as i64;
            let signed_count = if node.closed { -raw_count } else { raw_count };
            node.dict.set("Count", Object::Integer(signed_count));
        }
        target.set_object(output_ids[idx], node.dict);
    }

    let first_root = output_ids[*combined_roots.first().unwrap()];
    let last_root = output_ids[*combined_roots.last().unwrap()];
    target.set_object(
        root_id,
        dictionary! {
            "Type" => "Outlines",
            "First" => Object::Reference(first_root),
            "Last" => Object::Reference(last_root),
            "Count" => Object::Integer(root_visible_count as i64),
        },
    );
    Some(root_id)
}
