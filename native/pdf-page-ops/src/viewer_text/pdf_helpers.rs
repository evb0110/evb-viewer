//! Bounded PDF object resolution, 2D affine transforms, resource loading,
//! range-backed stream decoding, and strict content parsing for `viewer_text`.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};

use lopdf::{content::Operation, Dictionary, Document, Object, ObjectId, Stream};

use super::{Decline, MAX_REF_DEPTH, MAX_RESOURCE_ENTRIES};
use crate::{ByteSource, SourcePdf};

/// Resolves an indirect reference chain up to `MAX_REF_DEPTH`, returning the
/// final resolved `ObjectId` (if any) and the target object. Fails closed on
/// cycles, missing objects, or excessive depth.
pub(super) fn resolve_object<'a>(
    document: &'a Document,
    mut object: &'a Object,
) -> Option<(Option<ObjectId>, &'a Object)> {
    const STACK_CAP: usize = 8;
    let mut last_id = None;
    let mut stack = [(0u32, 0u16); STACK_CAP];
    let mut stack_len = 0usize;
    let mut overflow: Option<HashSet<ObjectId>> = None;
    for _ in 0..MAX_REF_DEPTH {
        match object {
            Object::Reference(id) => {
                if let Some(seen) = overflow.as_mut() {
                    if !seen.insert(*id) {
                        return None;
                    }
                } else {
                    if stack[..stack_len].contains(id) {
                        return None;
                    }
                    if stack_len < STACK_CAP {
                        stack[stack_len] = *id;
                        stack_len += 1;
                    } else {
                        let mut seen = HashSet::with_capacity(STACK_CAP * 2);
                        for &prev in &stack {
                            seen.insert(prev);
                        }
                        seen.insert(*id);
                        overflow = Some(seen);
                    }
                }
                last_id = Some(*id);
                object = document.objects.get(id)?;
            }
            other => return Some((last_id, other)),
        }
    }
    None
}

pub(super) fn resolve_dict<'a>(
    document: &'a Document,
    object: &'a Object,
) -> Option<(Option<ObjectId>, &'a Dictionary)> {
    let (id, obj) = resolve_object(document, object)?;
    Some((id, obj.as_dict().ok()?))
}

pub(super) fn resolve_stream<'a>(
    document: &'a Document,
    object: &'a Object,
) -> Option<(Option<ObjectId>, &'a Stream)> {
    let (id, obj) = resolve_object(document, object)?;
    Some((id, obj.as_stream().ok()?))
}

pub(super) fn resolve_array<'a>(
    document: &'a Document,
    object: &'a Object,
) -> Option<&'a Vec<Object>> {
    resolve_object(document, object)?.1.as_array().ok()
}

pub(super) fn resolve_name<'a>(document: &'a Document, object: &'a Object) -> Option<&'a [u8]> {
    resolve_object(document, object)?.1.as_name().ok()
}

#[inline]
pub(super) fn normalize_zero(v: f64) -> f64 {
    if v == 0.0 {
        0.0
    } else {
        v
    }
}

pub(super) fn object_to_finite_f64(object: &Object) -> Option<f64> {
    let value = match *object {
        Object::Integer(v) => v as f64,
        Object::Real(v) => crate::scan_cleanup_pdf::written_real(f64::from(v)),
        _ => return None,
    };
    value.is_finite().then_some(normalize_zero(value))
}

pub(super) fn resolve_number(document: &Document, object: &Object) -> Option<f64> {
    let (_, obj) = resolve_object(document, object)?;
    object_to_finite_f64(obj)
}

/// Reads an indirect stream's encoded bytes through `SourcePdf::with_bytes`
/// (when range-backed) and strictly decompresses it via `crate::decode_stream_strict`.
pub(super) fn read_and_decode_stream<S: ByteSource>(
    pdf: &SourcePdf<S>,
    stream_id: Option<ObjectId>,
    stream: &Stream,
    encoded_limit: usize,
    decoded_limit: usize,
) -> Result<Vec<u8>, Decline> {
    let loaded: Cow<'_, Stream> = match stream_id {
        Some(id) => pdf
            .with_bytes(id, stream, encoded_limit)
            .map_err(|_| Decline::StreamReadOrBudget)?,
        None => Cow::Borrowed(stream),
    };
    crate::decode_stream_strict(&pdf.document, &loaded, decoded_limit)
        .ok_or(Decline::StreamReadOrBudget)
}

/// Strictly parses a complete PDF content stream through EOF using the crate's
/// inline-image preflight + `Content::decode_strict`.
pub(super) fn parse_content_strict(bytes: &[u8]) -> Result<Vec<Operation>, Decline> {
    let (parsed, _inline_images) =
        crate::content_parse::parse_complete_content_with_inline_images(bytes)
            .map_err(|_| Decline::IncompleteContentStream)?;
    parsed
        .map(|content| content.operations)
        .map_err(|_| Decline::IncompleteContentStream)
}

/// 2D affine transform in PDF row-vector convention `[a b c d e f]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Matrix2D {
    pub(super) a: f64,
    pub(super) b: f64,
    pub(super) c: f64,
    pub(super) d: f64,
    pub(super) e: f64,
    pub(super) f: f64,
}

impl Matrix2D {
    pub(super) const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    pub(super) fn as_array(self) -> [f64; 6] {
        [
            normalize_zero(self.a),
            normalize_zero(self.b),
            normalize_zero(self.c),
            normalize_zero(self.d),
            normalize_zero(self.e),
            normalize_zero(self.f),
        ]
    }

    pub(super) fn from_operands(operands: &[Object]) -> Option<Self> {
        if operands.len() != 6 {
            return None;
        }
        Some(Self {
            a: object_to_finite_f64(&operands[0])?,
            b: object_to_finite_f64(&operands[1])?,
            c: object_to_finite_f64(&operands[2])?,
            d: object_to_finite_f64(&operands[3])?,
            e: object_to_finite_f64(&operands[4])?,
            f: object_to_finite_f64(&operands[5])?,
        })
    }

    pub(super) fn from_array(document: &Document, items: &[Object]) -> Option<Self> {
        if items.len() != 6 {
            return None;
        }
        Some(Self {
            a: resolve_number(document, &items[0])?,
            b: resolve_number(document, &items[1])?,
            c: resolve_number(document, &items[2])?,
            d: resolve_number(document, &items[3])?,
            e: resolve_number(document, &items[4])?,
            f: resolve_number(document, &items[5])?,
        })
    }

    /// PDF concatenation: `result = self * outer` (matches `Util.transform(outer, self)`).
    pub(super) fn concat_onto(self, outer: Self) -> Result<Self, Decline> {
        let a = self.a * outer.a + self.b * outer.c;
        let b = self.a * outer.b + self.b * outer.d;
        let c = self.c * outer.a + self.d * outer.c;
        let d = self.c * outer.b + self.d * outer.d;
        let e = self.e * outer.a + self.f * outer.c + outer.e;
        let f = self.e * outer.b + self.f * outer.d + outer.f;
        if !(a.is_finite()
            && b.is_finite()
            && c.is_finite()
            && d.is_finite()
            && e.is_finite()
            && f.is_finite())
        {
            return Err(Decline::SingularOrNonFiniteTransform);
        }
        Ok(Self {
            a: normalize_zero(a),
            b: normalize_zero(b),
            c: normalize_zero(c),
            d: normalize_zero(d),
            e: normalize_zero(e),
            f: normalize_zero(f),
        })
    }

    /// `T(tx, ty) * self`: translates the local origin by `(tx, ty)`.
    pub(super) fn translate_local(self, tx: f64, ty: f64) -> Result<Self, Decline> {
        let e = self.e + tx * self.a + ty * self.c;
        let f = self.f + tx * self.b + ty * self.d;
        if !(e.is_finite() && f.is_finite()) {
            return Err(Decline::SingularOrNonFiniteTransform);
        }
        Ok(Self {
            e: normalize_zero(e),
            f: normalize_zero(f),
            ..self
        })
    }
}

/// Effective resource scope for a page or Form XObject.
#[derive(Clone, Debug, Default)]
pub(super) struct LoadedResources {
    pub(super) fonts: BTreeMap<Vec<u8>, Object>,
    pub(super) xobjects: BTreeMap<Vec<u8>, Object>,
    pub(super) properties: BTreeMap<Vec<u8>, Object>,
    pub(super) ext_g_states: BTreeMap<Vec<u8>, Object>,
}

impl LoadedResources {
    /// Resolves the page's effective `/Resources` dictionary using the crate's
    /// inheritable page-tree resolver (ISO 32000-1 §7.7.3.4: nearest ancestor wins).
    pub(super) fn for_page(document: &Document, page_id: ObjectId) -> Result<Self, Decline> {
        let inherited =
            crate::page_geometry::resolve_inherited_object(document, page_id, b"Resources")
                .map_err(|_| Decline::MalformedPageStructure)?;
        let Some(raw_resources) = inherited else {
            return Ok(Self::default());
        };
        let (_, resolved) =
            resolve_object(document, raw_resources).ok_or(Decline::MalformedPageStructure)?;
        match resolved {
            Object::Null => Ok(Self::default()),
            Object::Dictionary(dict) => Self::from_dictionary(document, dict),
            _ => Err(Decline::MalformedPageStructure),
        }
    }

    pub(super) fn from_dictionary(document: &Document, dict: &Dictionary) -> Result<Self, Decline> {
        let mut out = Self::default();
        load_resource_subdict(document, dict, b"Font", &mut out.fonts)?;
        load_resource_subdict(document, dict, b"XObject", &mut out.xobjects)?;
        load_resource_subdict(document, dict, b"Properties", &mut out.properties)?;
        load_resource_subdict(document, dict, b"ExtGState", &mut out.ext_g_states)?;
        Ok(out)
    }
}

fn load_resource_subdict(
    document: &Document,
    resources: &Dictionary,
    key: &[u8],
    target: &mut BTreeMap<Vec<u8>, Object>,
) -> Result<(), Decline> {
    let Ok(raw) = resources.get(key) else {
        return Ok(());
    };
    let (_, resolved) = resolve_object(document, raw).ok_or(Decline::MalformedPageStructure)?;
    match resolved {
        Object::Null => Ok(()),
        Object::Dictionary(sub) => {
            if sub.len() > MAX_RESOURCE_ENTRIES {
                return Err(Decline::BudgetExceeded);
            }
            for (name, value) in sub {
                target.insert(name.clone(), value.clone());
            }
            Ok(())
        }
        _ => Err(Decline::MalformedPageStructure),
    }
}
