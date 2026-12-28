//! Rebuilds field/widget membership and indexed exports as one output graph.
use super::*;
use crate::catalog::CatalogWalkState;
use crate::split_output::SplitAnnotationMap;

pub(crate) fn split_form(
    source: &Document,
    target: &mut Document,
    annotations: &SplitAnnotationMap,
) -> Result<Option<Dictionary>> {
    let mut fields = FieldWalk::default();
    split_form_with_copy(source, target, annotations, &mut fields, &mut Ok)
}

pub(crate) fn split_form_with_copy(
    source: &Document,
    target: &mut Document,
    annotations: &SplitAnnotationMap,
    walk: &mut FieldWalk,
    copy: &mut impl FnMut(Object) -> Result<Object>,
) -> Result<Option<Dictionary>> {
    let Ok(form) = source.catalog()?.get(b"AcroForm") else {
        return Ok(None);
    };
    // A form that is null or points at nothing is no form.
    let source_form = match source.resolved(form) {
        Ok(Object::Null) => return Ok(None),
        Ok(form) => form.as_dict()?,
        Err(_) if is_dangling_ref(source, form) => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut form = source_form.clone();
    form.remove(b"Fields");
    form.remove(b"CO");
    let mut form = copy(Object::Dictionary(form))?.as_dict()?.clone();
    let mut roots = Vec::new();
    let listed = source_form
        .get(b"Fields")
        .ok()
        .and_then(|fields| source.resolved(fields).ok())
        .and_then(|fields| fields.as_array().ok())
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter(|field| is_form_field(source, field))
        .collect::<Vec<_>>();
    // A field that /Fields and its parent both list belongs below the parent,
    // which passes down its name and value. So the parents go first.
    let nested = nested_fields(source, &listed);
    let (below, tops): (Vec<_>, Vec<_>) = listed.into_iter().partition(|field| {
        field
            .as_reference()
            .is_ok_and(|field| nested.contains(&field))
    });
    for field in tops.into_iter().chain(below) {
        for field in split_form_field(
            source,
            target,
            field,
            (None, None, 0),
            annotations,
            walk,
            copy,
            0,
        )? {
            roots.push(field.into());
        }
    }
    form.set("Fields", roots);
    if let Ok(order) = source_form.get(b"CO") {
        let resolved = match source.resolved(order) {
            Ok(Object::Null) => None,
            Ok(resolved) => Some(resolved),
            Err(_) if is_dangling_ref(source, order) => None,
            Err(error) => return Err(error),
        };
        if let Some(resolved) = resolved {
            let order = resolved
                .as_array()?
                .iter()
                .filter_map(|field| {
                    field
                        .as_reference()
                        .ok()
                        .and_then(|id| walk.kept.get(&id))
                        .copied()
                        .map(Object::Reference)
                })
                .collect::<Vec<_>>();
            form.set("CO", order);
        }
    }
    Ok(Some(form))
}

fn is_dangling_ref<'a>(source: &'a Document, mut object: &'a Object) -> bool {
    for _ in 0..128 {
        let Ok(object_id) = object.as_reference() else {
            return false;
        };
        let Some(next) = source.stored_object(object_id) else {
            return true;
        };
        object = next;
    }
    false
}

/// Whether `field`, an entry of a form's /Fields or of a field's /Kids, is a
/// field. qpdf ignores an entry that does not resolve to a dictionary, and no
/// output carries one.
pub(crate) fn is_form_field(document: &Document, field: &Object) -> bool {
    document
        .resolved(field)
        .is_ok_and(|field| field.as_dict().is_ok())
}

/// The fields that a field listed in /Fields has below it.
fn nested_fields(source: &Document, listed: &[&Object]) -> HashSet<ObjectId> {
    let mut nested = HashSet::new();
    let mut state = CatalogWalkState::new();
    let mut pending = listed.to_vec();
    while let Some(field) = pending.pop() {
        if !state.enter(field) {
            continue;
        }
        let kids = source
            .resolved(field)
            .ok()
            .and_then(|field| field.as_dict().ok()?.get(b"Kids").ok())
            .and_then(|kids| source.resolved(kids).ok()?.as_array().ok());
        for kid in kids.into_iter().flatten() {
            nested.extend(kid.as_reference().ok());
            pending.push(kid);
        }
    }
    nested
}

#[derive(Default)]
pub(crate) struct FieldWalk {
    pub(crate) original: Vec<ObjectId>,
    pub(crate) kept: HashMap<ObjectId, ObjectId>,
    pub(crate) affected: Vec<(ObjectId, bool, bool)>,
    pub(crate) dropped: usize,
    pub(crate) preserve_combined: bool,
    state: CatalogWalkState,
    /// The fields from the root down to the one being read.
    open: HashSet<ObjectId>,
}

const FIELD_KEYS: &[&[u8]] = &[
    b"FT", b"T", b"TU", b"TM", b"Ff", b"V", b"DV", b"DA", b"Q", b"DS", b"RV", b"Opt", b"MaxLen",
    b"TI", b"I", b"Lock", b"SV",
];

fn split_form_field(
    source: &Document,
    target: &mut Document,
    object: &Object,
    (parent, field_type, flags): (Option<ObjectId>, Option<&[u8]>, i64),
    annotations: &SplitAnnotationMap,
    walk: &mut FieldWalk,
    copy: &mut impl FnMut(Object) -> Result<Object>,
    depth: usize,
) -> Result<Vec<ObjectId>> {
    let reference = object.as_reference().ok();
    if depth >= 256 || reference.is_some_and(|id| walk.open.contains(&id)) {
        return Err("Split field tree contains a cycle or exceeds catalog traversal limits".into());
    }
    if !walk.state.enter(object) {
        if walk.state.exhausted() {
            return Err("Split field tree exceeds catalog traversal limits".into());
        }
        // Listed twice: it keeps its first place.
        return Ok(Vec::new());
    }
    let (source_id, field) = source.dereference(object)?;
    walk.original.extend(source_id);
    let field = field.as_dict()?;
    let field_type = field
        .get_deref(b"FT", source)
        .and_then(Object::as_name)
        .ok()
        .or(field_type);
    let flags = field
        .get_deref(b"Ff", source)
        .and_then(Object::as_i64)
        .unwrap_or(flags);
    let source_field = field;
    let widget = field
        .get_deref(b"Subtype", source)
        .and_then(Object::as_name)
        .ok()
        == Some(b"Widget");
    let mut field = source_field.clone();
    field.remove(b"Kids");
    field.remove(b"Parent");
    if widget {
        // Its copy on the page carries its actions. Only a field of several copies takes /AA from here.
        field.remove(b"A");
        if source_id
            .and_then(|id| annotations.get(&id))
            .is_none_or(|copies| copies.len() < 2)
        {
            field.remove(b"AA");
        }
    }
    let mut field = copy(Object::Dictionary(field))?.as_dict()?.clone();
    let id = if widget {
        let copies = source_id.and_then(|id| annotations.get(&id));
        let Some(copies) = copies.filter(|copies| !copies.is_empty()) else {
            walk.dropped += 1;
            return Ok(Vec::new());
        };
        if let Some(parent) = parent.filter(|_| !FIELD_KEYS.iter().any(|key| field.has(key))) {
            for (_, id) in copies {
                target.get_dictionary_mut(*id)?.set("Parent", parent);
            }
            if let Some(source_id) = source_id {
                walk.kept.insert(source_id, copies[0].1);
            }
            return Ok(copies.iter().map(|(_, id)| *id).collect());
        }
        if copies.len() == 1 {
            let id = copies[0].1;
            let widget = target.get_dictionary_mut(id)?;
            if let Some(parent) = parent {
                widget.set("Parent", parent);
            } else {
                widget.remove(b"Parent");
            }
            if let Some(source_id) = source_id {
                walk.kept.insert(source_id, id);
            }
            return Ok(vec![id]);
        }
        // A duplicated combined field/widget becomes one field with multiple
        // widget children, preserving its name and value exactly once.
        let id = if walk.preserve_combined { source_id.unwrap_or_else(|| target.new_object_id()) } else { target.new_object_id() };
        let mut combined = Dictionary::new();
        for key in FIELD_KEYS.iter().copied().chain([b"AA".as_slice()]) {
            if let Ok(value) = field.get(key) {
                combined.set(key.to_vec(), value.clone());
            }
        }
        let mut kids = Vec::new();
        for (_, widget) in copies {
            let dictionary = target.get_dictionary_mut(*widget)?;
            for key in FIELD_KEYS {
                dictionary.remove(key);
            }
            dictionary.set("Parent", id);
            kids.push(Object::Reference(*widget));
        }
        combined.set("Kids", kids);
        field = combined;
        id
    } else {
        // Actions already copied by the caller must keep naming this rebuilt field.
        let id = match source_id {
            Some(id) => copy(Object::Reference(id))?.as_reference()?,
            None => target.new_object_id(),
        };
        if let Ok(kids) = source_field.get(b"Kids") {
            let kids = source.resolved(kids)?.as_array()?;
            let options = source_field
                .get(b"Opt")
                .ok()
                .and_then(|value| source.resolved(value).ok())
                .and_then(|value| value.as_array().ok())
                .filter(|options| field_type == Some(b"Btn") && options.len() == kids.len());
            let mut kept = Vec::new();
            let mut kept_options = Vec::new();
            let before = walk.dropped;
            walk.open.extend(reference);
            for (index, child) in kids.iter().enumerate() {
                if !is_form_field(source, child) {
                    continue;
                }
                for child in split_form_field(
                    source,
                    target,
                    child,
                    (Some(id), field_type, flags),
                    annotations,
                    walk,
                    copy,
                    depth + 1,
                )? {
                    kept.push(Object::Reference(child));
                    if let Some(options) = options {
                        kept_options.push(copy(options[index].clone())?);
                    }
                }
            }
            if let Some(id) = reference {
                walk.open.remove(&id);
            }
            if options.is_some() {
                field.set("Opt", kept_options);
            }
            if kept.is_empty() {
                return Ok(Vec::new());
            }
            if walk.dropped != before {
                let radio = field_type == Some(b"Btn") && flags & 32768 != 0;
                let unique = radio && unique_radio_value(source, source_field, kids) == Some(true);
                walk.affected.push((id, radio, unique));
            }
            field.set("Kids", kept);
        }
        id
    };
    if let Some(parent) = parent {
        field.set("Parent", parent);
    } else {
        field.remove(b"Parent");
    }
    if let Some(source_id) = source_id {
        walk.kept.insert(source_id, id);
    }
    target.set_object(id, field);
    Ok(vec![id])
}

/// Only leaves without an intervening override inherit this answer.
pub(crate) fn inheriting_leaves<'a>(
    doc: &'a Document,
    kids: &'a [Object],
    key: &[u8],
) -> Result<Vec<(&'a Object, &'a Dictionary)>> {
    let mut pending: Vec<_> = kids.iter().collect();
    let mut leaves = Vec::new();
    let mut remaining = crate::catalog::CATALOG_WALK_NODE_LIMIT;
    while let Some(item) = pending.pop() {
        remaining = remaining
            .checked_sub(1)
            .ok_or("Cannot omit form answers beyond traversal limit")?;
        let child = doc.resolved(item)?.as_dict()?;
        if child.has(key) {
            continue;
        }
        if let Ok(next) = child.get(b"Kids") {
            let next = doc.resolved(next)?.as_array()?;
            if next.len() + pending.len() > remaining {
                return Err("Cannot omit form answers beyond traversal limit".into());
            }
            pending.extend(next);
        } else {
            leaves.push((item, child));
        }
    }
    Ok(leaves)
}

/// A missing /AS can only be inferred before pruning the competing choices.
fn unique_radio_value(source: &Document, field: &Dictionary, kids: &[Object]) -> Option<bool> {
    let answer = field.get_deref(b"V", source).ok()?.as_name().ok()?;
    let mut found = false;
    for (_, widget) in inheriting_leaves(source, kids, b"V").ok()? {
        let ap = widget.get_deref(b"AP", source).ok()?.as_dict().ok()?;
        if ap.get_deref(b"N", source).ok()?.as_dict().ok()?.has(answer) {
            if found {
                return Some(false);
            }
            found = true;
        }
    }
    Some(found)
}
