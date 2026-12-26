//! Rebuilds field/widget membership and indexed exports as one output graph.
use super::*;
use crate::catalog::CatalogWalkState;
use crate::split_output::SplitAnnotationMap;

pub(crate) trait FormCloneTarget {
    fn target_mut(&mut self) -> &mut Document;
    fn copy_object(&mut self, object: Object) -> Result<Object>;
    fn reserve_field_id(&mut self, source_id: Option<ObjectId>) -> ObjectId;
}

struct IdentityFormTarget<'a>(&'a mut Document);

impl FormCloneTarget for IdentityFormTarget<'_> {
    fn target_mut(&mut self) -> &mut Document {
        self.0
    }

    fn copy_object(&mut self, object: Object) -> Result<Object> {
        Ok(object)
    }

    fn reserve_field_id(&mut self, source_id: Option<ObjectId>) -> ObjectId {
        source_id.unwrap_or_else(|| self.0.new_object_id())
    }
}

pub(crate) fn split_form(
    source: &Document,
    target: &mut Document,
    annotations: &SplitAnnotationMap,
) -> Result<Option<Dictionary>> {
    split_form_with_copy(source, &mut IdentityFormTarget(target), annotations)
}

pub(crate) fn split_form_with_copy(
    source: &Document,
    cloner: &mut impl FormCloneTarget,
    annotations: &SplitAnnotationMap,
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
    let mut form = cloner
        .copy_object(Object::Dictionary(form))?
        .as_dict()?
        .clone();
    let mut walk = FieldWalk::default();
    let mut fields = HashMap::new();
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
            cloner,
            field,
            (false, None),
            annotations,
            &mut fields,
            &mut walk,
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
                        .and_then(|id| fields.get(&id))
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
struct FieldWalk {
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
    cloner: &mut impl FormCloneTarget,
    object: &Object,
    // Whether this field has a parent field and the field type passed down.
    (has_parent, field_type): (bool, Option<&[u8]>),
    annotations: &SplitAnnotationMap,
    fields: &mut HashMap<ObjectId, ObjectId>,
    walk: &mut FieldWalk,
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
    let source_field = field.as_dict()?;
    let field_type = source_field
        .get(b"FT")
        .ok()
        .and_then(|value| source.resolved(value).ok())
        .and_then(|value| value.as_name().ok())
        .or(field_type);
    let widget = source_field
        .get(b"Subtype")
        .ok()
        .and_then(|value| source.resolved(value).ok())
        .and_then(|value| value.as_name().ok())
        == Some(b"Widget");
    if widget {
        let copies = source_id.and_then(|id| annotations.get(&id));
        let Some(copies) = copies.filter(|copies| !copies.is_empty()) else {
            return Ok(Vec::new());
        };
        if has_parent && !FIELD_KEYS.iter().any(|key| source_field.has(key)) {
            if let Some(source_id) = source_id {
                fields.insert(source_id, copies[0].1);
            }
            return Ok(copies.iter().map(|(_, id)| *id).collect());
        }
        if copies.len() == 1 {
            let id = copies[0].1;
            if !has_parent {
                cloner
                    .target_mut()
                    .get_dictionary_mut(id)?
                    .remove(b"Parent");
            }
            if let Some(source_id) = source_id {
                fields.insert(source_id, id);
            }
            return Ok(vec![id]);
        }
        // A duplicated combined field/widget becomes one field with multiple
        // widget children, preserving its name and value exactly once.
        let mut field = source_field.clone();
        field.remove(b"Kids");
        field.remove(b"Parent");
        field.remove(b"A");
        let field = cloner
            .copy_object(Object::Dictionary(field))?
            .as_dict()?
            .clone();
        let id = cloner.target_mut().new_object_id();
        let mut combined = Dictionary::new();
        for key in FIELD_KEYS.iter().copied().chain([b"AA".as_slice()]) {
            if let Ok(value) = field.get(key) {
                combined.set(key.to_vec(), value.clone());
            }
        }
        let mut kids = Vec::new();
        for (_, widget) in copies {
            let dictionary = cloner.target_mut().get_dictionary_mut(*widget)?;
            for key in FIELD_KEYS {
                dictionary.remove(key);
            }
            dictionary.set("Parent", id);
            kids.push(Object::Reference(*widget));
        }
        combined.set("Kids", kids);
        if let Some(source_id) = source_id {
            fields.insert(source_id, id);
        }
        cloner.target_mut().set_object(id, combined);
        return Ok(vec![id]);
    }
    let mut kept_ids = Vec::new();
    let mut kept_option_indices = Vec::new();
    let mut options = None;
    if let Ok(kids) = source_field.get(b"Kids") {
        let kids = source.resolved(kids)?.as_array()?;
        options = source_field
            .get(b"Opt")
            .ok()
            .and_then(|value| source.resolved(value).ok())
            .and_then(|value| value.as_array().ok())
            .filter(|options| field_type == Some(b"Btn") && options.len() == kids.len());
        walk.open.extend(reference);
        for (index, child) in kids.iter().enumerate() {
            if !is_form_field(source, child) {
                continue;
            }
            for child_id in split_form_field(
                source,
                cloner,
                child,
                (true, field_type),
                annotations,
                fields,
                walk,
                depth + 1,
            )? {
                kept_ids.push(child_id);
                if options.is_some() {
                    kept_option_indices.push(index);
                }
            }
        }
        if let Some(id) = reference {
            walk.open.remove(&id);
        }
        if kept_ids.is_empty() {
            return Ok(Vec::new());
        }
    }
    // Actions already copied by the caller must keep naming this rebuilt field.
    let id = cloner.reserve_field_id(source_id);
    let mut field = source_field.clone();
    field.remove(b"Kids");
    field.remove(b"Parent");
    if options.is_some() {
        field.remove(b"Opt");
    }
    let mut field = cloner
        .copy_object(Object::Dictionary(field))?
        .as_dict()?
        .clone();
    if let Some(options) = options {
        let mut kept_options = Vec::with_capacity(kept_option_indices.len());
        for index in kept_option_indices {
            kept_options.push(cloner.copy_object(options[index].clone())?);
        }
        field.set("Opt", kept_options);
    }
    if !kept_ids.is_empty() {
        for &child_id in &kept_ids {
            cloner
                .target_mut()
                .get_dictionary_mut(child_id)?
                .set("Parent", id);
        }
        field.set(
            "Kids",
            kept_ids
                .into_iter()
                .map(Object::Reference)
                .collect::<Vec<_>>(),
        );
    }
    if let Some(source_id) = source_id {
        fields.insert(source_id, id);
    }
    cloner.target_mut().set_object(id, field);
    Ok(vec![id])
}
