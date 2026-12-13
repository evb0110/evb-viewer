use crate::types::{domain_error, PdfObjectSource, Result};
use evb_pdf_wasm_support::pdf_catalog::{
    BookmarkActionTag, BookmarkActionValue, MAX_BOOKMARK_ACTION_SIZE,
};
use evb_pdf_wasm_support::NativeErrorCode;
use lopdf::{Dictionary, Object, ObjectId, StringFormat};
use std::collections::HashSet;

/// Reads an outline item's action as a value without object references, so
/// that page rewrites, which renumber objects, cannot retarget it. An object
/// the action refers to, such as its file specification, is read in place
/// within the same size and nesting ceilings. A `/Next` sub-action whose own
/// payload cannot be represented (for instance, a local page-targeting `GoTo`)
/// is pruned at the `/Next` action boundary while keeping the root action and
/// any remaining valid `/Next` siblings; size and nesting ceilings still apply
/// to the whole action.
pub(super) fn kept_bookmark_action(
    document: &impl PdfObjectSource,
    action: &Dictionary,
    title: &str,
) -> Option<BookmarkActionValue> {
    let action = Object::Dictionary(action.clone());
    let mut active = HashSet::new();
    bookmark_action_value_inner(
        document,
        &action,
        0,
        &mut { MAX_BOOKMARK_ACTION_SIZE },
        &mut active,
        true,
    )
    .map_err(|reason| {
        eprintln!(
            "{}",
            serde_json::json!({"level": "warning", "event": "outline_action_not_kept", "title": title, "reason": reason})
        )
    })
    .ok()
}

const ACTION_CEILING_REASON: &str = "it exceeds the size or nesting ceiling";
const PDF_REFERENCE_LIMIT: usize = 128;

fn resolve_action_object<'a>(
    document: &'a impl PdfObjectSource,
    mut object: &'a Object,
    active: &mut HashSet<ObjectId>,
    entered: &mut Vec<ObjectId>,
) -> std::result::Result<&'a Object, &'static str> {
    for _ in 0..PDF_REFERENCE_LIMIT {
        let Ok(object_id) = object.as_reference() else {
            return Ok(object);
        };
        if !active.insert(object_id) {
            return Err("it contains a reference cycle");
        }
        entered.push(object_id);
        object = document
            .stored_object(object_id)
            .ok_or("it refers to a missing object")?;
    }
    Err("it exceeds the dereference ceiling")
}

fn serialize_next_item(
    document: &impl PdfObjectSource,
    item: &Object,
    depth: usize,
    budget: &mut usize,
    active: &mut HashSet<ObjectId>,
) -> std::result::Result<Vec<BookmarkActionValue>, &'static str> {
    if depth > 16 {
        return Err(ACTION_CEILING_REASON);
    }
    let mut entered = Vec::new();
    let result = (|| -> std::result::Result<Vec<BookmarkActionValue>, &'static str> {
        let resolved = match resolve_action_object(document, item, active, &mut entered) {
            Ok(resolved) => resolved,
            Err(_) => return Ok(Vec::new()),
        };
        let Ok(dictionary) = resolved.as_dict() else {
            return Ok(Vec::new());
        };
        let is_page = dictionary
            .get(b"Type")
            .and_then(Object::as_name)
            .is_ok_and(|kind| kind == b"Page" || kind == b"Pages");
        if is_page {
            return Ok(Vec::new());
        }
        // Charge the node itself against the shared ceiling before inspecting
        // /Next so deep chains still hit the nesting/size limit.
        let own_bytes: usize = dictionary.iter().map(|(key, _)| key.len()).sum();
        *budget = budget
            .checked_sub(1 + own_bytes)
            .ok_or(ACTION_CEILING_REASON)?;

        let mut next_children = Vec::new();
        if let Ok(next_value) = dictionary.get(b"Next") {
            next_children = serialize_next_field(document, next_value, depth + 1, budget, active)?;
        }

        // Local GoTo sub-actions inside /Next target document pages that the
        // editable bookmark DTO cannot remap; prune only this sub-action.
        let is_local_goto = dictionary
            .get(b"S")
            .ok()
            .and_then(|s| document.resolved(s).ok())
            .and_then(|s| s.as_name().ok())
            == Some(b"GoTo");
        if is_local_goto {
            return Ok(next_children);
        }

        let mut entries = Vec::with_capacity(dictionary.len());
        for (key, value) in dictionary.iter() {
            if key.as_slice() == b"Next" {
                continue;
            }
            let Ok(key_str) = String::from_utf8(key.clone()) else {
                return Ok(next_children);
            };
            match bookmark_action_value_inner(document, value, depth + 1, budget, active, false) {
                Ok(serialized) => entries.push((key_str, serialized)),
                Err(reason) if reason == ACTION_CEILING_REASON => return Err(reason),
                Err(_) => return Ok(next_children),
            }
        }
        match next_children.len() {
            0 => {}
            1 => entries.push(("Next".to_string(), next_children.pop().unwrap())),
            _ => entries.push((
                "Next".to_string(),
                BookmarkActionValue::Array(next_children),
            )),
        }
        Ok(vec![BookmarkActionValue::Tagged(BookmarkActionTag::Dict(
            entries,
        ))])
    })();
    for id in entered {
        active.remove(&id);
    }
    result
}

fn serialize_next_field(
    document: &impl PdfObjectSource,
    next_object: &Object,
    depth: usize,
    budget: &mut usize,
    active: &mut HashSet<ObjectId>,
) -> std::result::Result<Vec<BookmarkActionValue>, &'static str> {
    if depth > 16 {
        return Err(ACTION_CEILING_REASON);
    }
    let mut entered = Vec::new();
    let resolved = match resolve_action_object(document, next_object, active, &mut entered) {
        Ok(resolved) => resolved,
        Err(_) => {
            for id in entered {
                active.remove(&id);
            }
            return Ok(Vec::new());
        }
    };
    let result = match resolved {
        Object::Array(items) => {
            let mut kept = Vec::new();
            for item in items {
                kept.extend(serialize_next_item(document, item, depth, budget, active)?);
            }
            Ok(kept)
        }
        Object::Dictionary(_) => {
            // Release entered IDs so `serialize_next_item` tracks the action ID once.
            for id in entered.drain(..) {
                active.remove(&id);
            }
            serialize_next_item(document, next_object, depth, budget, active)
        }
        _ => Ok(Vec::new()),
    };
    for id in entered {
        active.remove(&id);
    }
    result
}

pub(super) fn bookmark_action_value<'a>(
    document: &'a impl PdfObjectSource,
    object: &'a Object,
    depth: usize,
    budget: &mut usize,
) -> std::result::Result<BookmarkActionValue, &'static str> {
    let mut active = HashSet::new();
    bookmark_action_value_inner(document, object, depth, budget, &mut active, false)
}

fn bookmark_action_value_inner<'a>(
    document: &'a impl PdfObjectSource,
    object: &'a Object,
    depth: usize,
    budget: &mut usize,
    active: &mut HashSet<ObjectId>,
    is_action_dict: bool,
) -> std::result::Result<BookmarkActionValue, &'static str> {
    use BookmarkActionTag::*;
    if let Object::Reference(id) = object {
        if !active.insert(*id) {
            return Err("it contains a reference cycle");
        }
        let result = (|| {
            let target = document
                .stored_object(*id)
                .ok_or("it refers to a missing object")?;
            let kind = target
                .as_dict()
                .and_then(|value| value.get(b"Type")?.as_name());
            if kind.is_ok_and(|kind| kind == b"Page" || kind == b"Pages") {
                return Err("it refers to a page");
            }
            bookmark_action_value_inner(document, target, depth + 1, budget, active, is_action_dict)
        })();
        active.remove(id);
        return result;
    }
    let own_bytes = match object {
        Object::Name(bytes) | Object::String(bytes, _) => bytes.len(),
        Object::Dictionary(dictionary) => dictionary.iter().map(|(key, _)| key.len()).sum(),
        _ => 0,
    };
    *budget = budget
        .checked_sub(1 + own_bytes)
        .filter(|_| depth <= 16)
        .ok_or(ACTION_CEILING_REASON)?;
    let text = |bytes: &[u8]| String::from_utf8(bytes.to_vec()).map_err(|_| "a name is not UTF-8");
    Ok(match object {
        Object::Null => BookmarkActionValue::Null,
        Object::Boolean(value) => BookmarkActionValue::Boolean(*value),
        Object::Integer(value) => BookmarkActionValue::Integer(*value),
        Object::Real(value) => BookmarkActionValue::Tagged(Real(f64::from(*value))),
        Object::Name(name) => BookmarkActionValue::Tagged(Name(text(name)?)),
        Object::String(bytes, StringFormat::Literal) => {
            BookmarkActionValue::Tagged(Literal(bytes.clone()))
        }
        Object::String(bytes, StringFormat::Hexadecimal) => {
            BookmarkActionValue::Tagged(Hex(bytes.clone()))
        }
        Object::Array(items) => BookmarkActionValue::Array(
            items
                .iter()
                .map(|item| {
                    bookmark_action_value_inner(document, item, depth + 1, budget, active, false)
                })
                .collect::<std::result::Result<_, _>>()?,
        ),
        Object::Dictionary(dictionary) => {
            let mut entries = Vec::with_capacity(dictionary.len());
            for (key, value) in dictionary.iter() {
                if is_action_dict && key.as_slice() == b"Next" {
                    let mut next_children =
                        serialize_next_field(document, value, depth + 1, budget, active)?;
                    match next_children.len() {
                        0 => {}
                        1 => entries.push(("Next".to_string(), next_children.pop().unwrap())),
                        _ => entries.push((
                            "Next".to_string(),
                            BookmarkActionValue::Array(next_children),
                        )),
                    }
                    continue;
                }
                entries.push((
                    text(key)?,
                    bookmark_action_value_inner(document, value, depth + 1, budget, active, false)?,
                ));
            }
            BookmarkActionValue::Tagged(Dict(entries))
        }
        Object::Stream(_) => return Err("it holds a stream"),
        Object::Reference(_) => unreachable!("references are read in place above"),
    })
}

pub fn bookmark_action_object(value: &BookmarkActionValue) -> Result<Object> {
    if value.size() > MAX_BOOKMARK_ACTION_SIZE
        || !matches!(
            value,
            BookmarkActionValue::Tagged(BookmarkActionTag::Dict(_))
        )
    {
        return Err(domain_error(
            NativeErrorCode::InvalidRequest,
            "Bookmark action must be a dictionary within the size ceiling",
        ));
    }
    bookmark_value_object(value)
}

/// The source form of a destination name: a name or a string within the
/// action size ceiling.
pub fn bookmark_name_object(value: &BookmarkActionValue) -> Result<Object> {
    use BookmarkActionTag::*;
    if value.size() > MAX_BOOKMARK_ACTION_SIZE
        || !matches!(
            value,
            BookmarkActionValue::Tagged(Name(_) | Literal(_) | Hex(_))
        )
    {
        return Err(domain_error(
            NativeErrorCode::InvalidRequest,
            "Bookmark name must be a name or string within the size ceiling",
        ));
    }
    bookmark_value_object(value)
}

fn bookmark_value_object(value: &BookmarkActionValue) -> Result<Object> {
    use BookmarkActionTag::*;
    Ok(match value {
        BookmarkActionValue::Null => Object::Null,
        BookmarkActionValue::Boolean(value) => Object::Boolean(*value),
        BookmarkActionValue::Integer(value) => Object::Integer(*value),
        BookmarkActionValue::Array(items) => Object::Array(
            items
                .iter()
                .map(bookmark_value_object)
                .collect::<Result<_>>()?,
        ),
        BookmarkActionValue::Tagged(Real(value)) if (*value as f32).is_finite() => {
            Object::Real(*value as f32)
        }
        BookmarkActionValue::Tagged(Real(_)) => {
            return Err("Bookmark action number is not finite".into())
        }
        BookmarkActionValue::Tagged(Name(name)) => Object::Name(name.as_bytes().to_vec()),
        BookmarkActionValue::Tagged(Literal(bytes)) => {
            Object::String(bytes.clone(), StringFormat::Literal)
        }
        BookmarkActionValue::Tagged(Hex(bytes)) => {
            Object::String(bytes.clone(), StringFormat::Hexadecimal)
        }
        BookmarkActionValue::Tagged(Dict(entries)) => {
            let mut dictionary = Dictionary::new();
            for (key, value) in entries {
                dictionary.set(key.as_bytes().to_vec(), bookmark_value_object(value)?);
            }
            Object::Dictionary(dictionary)
        }
    })
}
