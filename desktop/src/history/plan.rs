//! The annotation part of one Save's immutable plan (`annotationSavePlan.ts`) and the writer's identity
//! report (`nativePdfIdentityBindings.ts`).
//!
//! History keeps deleted drafts for undo, but the PDF never held them: a deletion becomes a step only for
//! an entity with evidence of a PDF object. Every live dirty entity writes, then binds its identity. Steps
//! run in one canonical order whatever the backend. Page operations, metadata and OCR join the plan with
//! M18 and M20.

use super::annotations::{Binding, Entity, Kind};
use serde_json::{Map, Value, json};
use std::collections::{BTreeSet, HashMap};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Operation {
    PrepareFreeTextAppearance,
    WriteFreeTextContents,
    WriteTextMarkup,
    WriteShape,
    DeleteAnnotation,
    BindIdentities,
}

impl Operation {
    pub fn name(self) -> &'static str {
        match self {
            Self::PrepareFreeTextAppearance => "prepare-free-text-appearance",
            Self::WriteFreeTextContents => "write-free-text-contents",
            Self::WriteTextMarkup => "write-text-markup",
            Self::WriteShape => "write-shape",
            Self::DeleteAnnotation => "delete-annotation",
            Self::BindIdentities => "bind-identities",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Step {
    pub id: String,
    pub annotation_id: String,
    pub operation: Operation,
    pub depends_on: Vec<String>,
    pub fields: Map<String, Value>,
}

#[derive(Debug, Clone)]
pub struct Plan {
    pub steps: Vec<Step>,
    /// What the read-back must find, as the store held it at the frontier.
    pub expected: Vec<Entity>,
    pub changed_object_refs: Vec<String>,
    /// For existing annotations in `expected` that have a text field, whether that
    /// text differs from the working bytes (`false` on geometry/colour-only edits).
    pub text_changed: HashMap<String, bool>,
}

const MAX_TARGETED_OBJECT_REFS: usize = 128;

fn fields_of(kind: Kind) -> &'static [&'static str] {
    match kind {
        Kind::TextBox => &[
            "text",
            "rect",
            "rotation",
            "fontSize",
            "color",
            "author",
            "createdAt",
            "modifiedAt",
        ],
        Kind::Note => &[
            "contents",
            "position",
            "color",
            "open",
            "author",
            "createdAt",
            "modifiedAt",
        ],
        Kind::TextMarkup => &[
            "subtype",
            "contents",
            "quadPoints",
            "color",
            "opacity",
            "author",
            "createdAt",
            "modifiedAt",
        ],
        Kind::PlacedImage => &[
            "rect",
            "rotation",
            "image",
            "author",
            "createdAt",
            "modifiedAt",
        ],
        Kind::Shape => &[
            "tool",
            "pdfSubtype",
            "lineStartStyle",
            "lineEndStyle",
            "rect",
            "points",
            "strokes",
            "strokeColor",
            "strokeWidth",
            "fill",
            "opacity",
            "author",
            "createdAt",
            "modifiedAt",
        ],
    }
}

fn record(entity: &Entity) -> Map<String, Value> {
    match serde_json::to_value(entity) {
        Ok(Value::Object(map)) => map,
        _ => unreachable!("an entity serializes to an object"),
    }
}

fn allowed_fields(entity: &Entity) -> Map<String, Value> {
    let record = record(entity);
    fields_of(entity.kind)
        .iter()
        .filter_map(|field| Some(((*field).to_owned(), record.get(*field)?.clone())))
        .collect()
}

fn digits(bytes: &[u8], at: usize) -> usize {
    bytes[at..]
        .iter()
        .take_while(|b| b.is_ascii_digit())
        .count()
}

fn spaces(text: &str, at: usize) -> usize {
    text[at..]
        .chars()
        .take_while(|c| c.is_whitespace())
        .map(char::len_utf8)
        .sum()
}

fn number(text: &str) -> Option<u64> {
    const MAX_SAFE: u64 = (1 << 53) - 1;
    let trimmed = text.trim_start_matches('0');
    if trimmed.len() > 16 {
        return None;
    }
    let value = if trimmed.is_empty() {
        0
    } else {
        trimmed.parse().ok()?
    };
    (value <= MAX_SAFE).then_some(value)
}

/// The first `N G R` in `text`, else the first compact `NR` or `NRG`, as the TypeScript patterns find them.
fn find_ref(text: &str) -> Option<(&str, &str)> {
    let bytes = text.as_bytes();
    let starts = || {
        (0..bytes.len()).filter(|&at| {
            bytes[at].is_ascii_digit() && (at == 0 || !bytes[at - 1].is_ascii_digit())
        })
    };
    for start in starts() {
        let object_end = start + digits(bytes, start);
        let gap = spaces(text, object_end);
        if gap == 0 {
            continue;
        }
        let generation = object_end + gap;
        let generation_len = digits(bytes, generation);
        if generation_len == 0 {
            continue;
        }
        let gap = spaces(text, generation + generation_len);
        let r = generation + generation_len + gap;
        if gap > 0
            && bytes.get(r).is_some_and(|b| b.eq_ignore_ascii_case(&b'r'))
            && !bytes.get(r + 1).is_some_and(u8::is_ascii_digit)
        {
            return Some((
                &text[start..object_end],
                &text[generation..generation + generation_len],
            ));
        }
    }
    for start in starts() {
        let object_end = start + digits(bytes, start);
        if bytes
            .get(object_end)
            .is_some_and(|b| b.eq_ignore_ascii_case(&b'r'))
        {
            let generation = object_end + 1;
            return Some((
                &text[start..object_end],
                &text[generation..generation + digits(bytes, generation)],
            ));
        }
    }
    None
}

/// `N G R` for any reference form the writer or parser uses; `None` for no valid reference.
pub fn normalize_object_ref(value: Option<&str>) -> Option<String> {
    let value = value.filter(|value| !value.is_empty())?.trim();
    let (object, generation) = find_ref(value)?;
    let object = number(object)?;
    let generation = if generation.is_empty() {
        0
    } else {
        number(generation)?
    };
    (object >= 1).then(|| format!("{object} {generation} R"))
}

fn keeps_deletion(entity: &Entity) -> bool {
    !entity.deleted
        || entity.persisted_revision >= 0
        || entity
            .identity
            .pdf_ref
            .as_deref()
            .is_some_and(|pdf_ref| !pdf_ref.is_empty())
        || (entity.kind == Kind::Shape && entity.materialized)
}

pub fn build(dirty: &[&Entity], entities: &[&Entity]) -> Plan {
    let serializable: Vec<&Entity> = dirty
        .iter()
        .copied()
        .filter(|e| keeps_deletion(e))
        .collect();
    let known_refs: Vec<Value> = entities
        .iter()
        .filter_map(|entity| entity.identity.pdf_ref.clone())
        .filter(|pdf_ref| !pdf_ref.is_empty())
        .map(Value::String)
        .collect();
    let mut steps: Vec<Step> = Vec::new();
    let mut earlier: HashMap<String, Vec<String>> = HashMap::new();
    let add = |steps: &mut Vec<Step>, earlier: &mut HashMap<String, Vec<String>>, step: Step| {
        earlier
            .entry(step.annotation_id.clone())
            .or_default()
            .push(step.id.clone());
        steps.push(step);
    };
    for entity in &serializable {
        let id = entity.identity.id.clone();
        let identity = serde_json::to_value(&entity.identity).unwrap();
        let kind = serde_json::to_value(entity.kind).unwrap();
        let step = |suffix: &str, operation, depends_on: Vec<String>, fields: Value| Step {
            id: format!("{id}:{suffix}"),
            annotation_id: id.clone(),
            operation,
            depends_on,
            fields: match fields {
                Value::Object(map) => map,
                _ => Map::new(),
            },
        };
        if entity.deleted {
            add(
                &mut steps,
                &mut earlier,
                step(
                    "delete",
                    Operation::DeleteAnnotation,
                    vec![],
                    json!({ "identity": identity, "pageIndex": entity.page_index, "kind": kind }),
                ),
            );
            continue;
        }
        match entity.kind {
            Kind::Note | Kind::TextBox => {
                let position = if entity.kind == Kind::Note {
                    "position"
                } else {
                    "rect"
                };
                let prepare = format!("{id}:prepare-free-text");
                add(
                    &mut steps,
                    &mut earlier,
                    step(
                        "prepare-free-text",
                        Operation::PrepareFreeTextAppearance,
                        vec![],
                        json!({ "position": entity.fields.get(position) }),
                    ),
                );
                add(
                    &mut steps,
                    &mut earlier,
                    step(
                        "contents",
                        Operation::WriteFreeTextContents,
                        vec![prepare],
                        Value::Object(allowed_fields(entity)),
                    ),
                );
            }
            // The native image writer owns placed-image appearances.
            Kind::PlacedImage => {}
            Kind::Shape | Kind::TextMarkup => add(
                &mut steps,
                &mut earlier,
                step(
                    "write",
                    if entity.kind == Kind::Shape {
                        Operation::WriteShape
                    } else {
                        Operation::WriteTextMarkup
                    },
                    vec![],
                    Value::Object(allowed_fields(entity)),
                ),
            ),
        }
        let mut fields = json!({
            "identity": identity, "pageIndex": entity.page_index, "kind": kind, "knownPdfRefs": known_refs,
        });
        if entity.kind == Kind::TextMarkup {
            fields["subtype"] = entity.fields.get("subtype").cloned().unwrap_or(Value::Null);
        }
        let depends_on = earlier.get(&id).cloned().unwrap_or_default();
        add(
            &mut steps,
            &mut earlier,
            step("bind", Operation::BindIdentities, depends_on, fields),
        );
    }
    steps.sort_by_key(|step| step.operation);
    let expected: Vec<Entity> = serializable.iter().map(|e| (*e).clone()).collect();
    let mut refs = Vec::new();
    for entity in &expected {
        if entity.deleted || refs.len() >= MAX_TARGETED_OBJECT_REFS {
            continue;
        }
        if let Some(pdf_ref) = normalize_object_ref(entity.identity.pdf_ref.as_deref())
            && !refs.contains(&pdf_ref)
        {
            refs.push(pdf_ref);
        }
    }
    Plan {
        steps,
        expected,
        changed_object_refs: refs,
        text_changed: HashMap::new(),
    }
}

pub use crate::pilot_edit::kinds::limits::{
    ANNOTATION_ID_BYTES, IDENTITY_CHUNK_BYTES as CHUNK_BYTES, IDENTITY_CHUNK_ITEMS as CHUNK_ITEMS,
    IDENTITY_SAVE_ITEMS as SAVE_ITEMS,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// One bounded native call's report.
    Chunk,
    /// A complete save's report.
    Save,
}

/// Validates the writer's identity report at the engine boundary.
pub fn normalize_bindings(value: Option<&Value>, scope: Scope) -> Result<Vec<Binding>, String> {
    let label = "identityBindings";
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let max = if scope == Scope::Chunk {
        CHUNK_ITEMS
    } else {
        SAVE_ITEMS
    };
    let entries = value
        .as_array()
        .filter(|entries| entries.len() <= max)
        .ok_or_else(|| format!("{label} must be an array with at most {max} items"))?;
    let mut ids = BTreeSet::new();
    let mut refs = BTreeSet::new();
    let mut bindings = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let entry = entry
            .as_object()
            .ok_or_else(|| format!("{label}[{index}] must be an object"))?;
        if entry.len() != 2 || !entry.contains_key("annotationId") || !entry.contains_key("pdfRef")
        {
            return Err(format!(
                "{label}[{index}] must contain only annotationId and pdfRef"
            ));
        }
        let annotation_id = entry["annotationId"]
            .as_str()
            .filter(|id| !id.trim().is_empty() && id.len() <= ANNOTATION_ID_BYTES)
            .ok_or_else(|| {
                format!(
                    "{label}[{index}].annotationId must be a non-empty string with at most {ANNOTATION_ID_BYTES} UTF-8 bytes"
                )
            })?
            .trim();
        if !ids.insert(annotation_id.to_owned()) {
            return Err(format!("{label} contains a duplicate annotation identity"));
        }
        let pdf_ref = entry["pdfRef"]
            .as_str()
            .ok_or_else(|| {
                format!("{label}[{index}].pdfRef must be a canonical PDF object reference")
            })?
            .trim();
        let canonical = pdf_ref
            .strip_suffix(" R")
            .and_then(|numbers| numbers.split_once(' '))
            .filter(|(object, generation)| {
                !object.is_empty()
                    && !generation.is_empty()
                    && !object.starts_with('0')
                    && object
                        .bytes()
                        .chain(generation.bytes())
                        .all(|b| b.is_ascii_digit())
            })
            .ok_or_else(|| format!("{label}[{index}].pdfRef must use the canonical N G R form"))?;
        if number(canonical.0).is_none() || number(canonical.1).is_none() {
            return Err(format!(
                "{label}[{index}].pdfRef must contain safe integer object numbers"
            ));
        }
        if !refs.insert(pdf_ref.to_owned()) {
            return Err(format!("{label} contains a duplicate PDF object reference"));
        }
        bindings.push(Binding {
            annotation_id: annotation_id.to_owned(),
            pdf_ref: pdf_ref.to_owned(),
        });
    }
    if scope == Scope::Chunk {
        let report: Vec<Value> = bindings
            .iter()
            .map(|binding| json!({ "annotationId": binding.annotation_id, "pdfRef": binding.pdf_ref }))
            .collect();
        if serde_json::to_string(&report).unwrap().len() > CHUNK_BYTES {
            return Err(format!("{label} exceeds the native report byte budget"));
        }
    }
    Ok(bindings)
}
