//! Resolve page content and Form resources for the display-list interpreter.
//! The resource path of an image is relative to this page and can only cross
//! named Forms, so decoding cannot address a different page by object id.
use crate::content_parse::parse_complete_content_with_inline_images;
use crate::load_policy::page_content_read_with_limit;
use crate::page_geometry::resolve_inherited_object;
use crate::page_sizes::resolved_dictionary;
use crate::page_tree_ops::BoundedPdfWriter;
use crate::pdf_source::{viewer_page_needs_appearance, ByteSource, SourcePdf};
use crate::scan_cleanup_pdf::{
    catalog_has_non_device_output_intent, decode_form_stream_with_limit,
    occurrence_color_space_scope, read_form_matrix, read_rect_values, resolve_stream_with_id,
    resource_scope, ResourceScope,
};
use crate::types::{PdfObjectSource, Result};
use crate::viewer_paths::{compile_page, ExtGStateUpdate};
use lopdf::{content::Operation, Dictionary, Document, Object, ObjectId, Stream};
use std::collections::HashSet;

#[path = "viewer_images.rs"]
pub(crate) mod images;
pub(crate) const MAX_FORM_DEPTH: usize = 12;
pub(crate) const MAX_CONTENT_BYTES: usize = 512 * 1024;

/// Returns `true` when the page carries a `/Group` entry that cannot be painted
/// faithfully by the flat Canvas2D display list.
///
/// Admits absent `/Group`, `/Group null`, and ordinary non-knockout page
/// transparency groups (`/S /Transparency`, optional `/Type /Group`, optional
/// `/CS` absent/`null`/`/DeviceRGB`/`[/DeviceRGB]`, optional boolean `/I`,
/// optional `/K` absent/`null`/`false`, and no unknown keys). Unsupported groups
/// stay on the Rust tile fallback.
pub(crate) fn page_group_is_unsupported(doc: &Document, page: &Dictionary) -> bool {
    let Ok(raw_group) = page.get(b"Group") else {
        return false;
    };
    let Ok(resolved_group) = doc.resolved(raw_group) else {
        return true;
    };
    let group = match resolved_group {
        Object::Null => return false,
        Object::Dictionary(dict) => dict,
        _ => return true,
    };
    let mut has_transparency_subtype = false;
    for (key, raw_val) in group {
        let Ok(val) = doc.resolved(raw_val) else {
            return true;
        };
        let ok = match key.as_slice() {
            b"Type" => {
                matches!(val, Object::Null) || val.as_name().ok() == Some(b"Group".as_slice())
            }
            b"S" => {
                let is_trans = val.as_name().ok() == Some(b"Transparency".as_slice());
                if is_trans {
                    has_transparency_subtype = true;
                }
                is_trans
            }
            b"CS" => match val {
                Object::Null => true,
                Object::Name(name) => name.as_slice() == b"DeviceRGB",
                Object::Array(items) if items.len() == 1 => {
                    doc.resolved(&items[0]).ok().and_then(|o| o.as_name().ok())
                        == Some(b"DeviceRGB".as_slice())
                }
                _ => false,
            },
            b"I" => matches!(val, Object::Null | Object::Boolean(_)),
            b"K" => matches!(val, Object::Null | Object::Boolean(false)),
            _ => false,
        };
        if !ok {
            return true;
        }
    }
    !has_transparency_subtype
}

/// An empty list is a blank page. Null declines the entire page, including
/// any partial commands compiled before an unsupported operator.
pub(crate) fn viewer_program<S: ByteSource>(
    pdf: &SourcePdf<S>,
    page_id: ObjectId,
) -> Result<Vec<u8>> {
    let doc = &pdf.document;
    let decline = || Ok(b"null".to_vec());
    let page = doc.get_dictionary(page_id)?;
    if viewer_page_needs_appearance(doc, page) || catalog_has_non_device_output_intent(doc) {
        return decline();
    }
    let Ok(resources) = Resources::page(doc, page_id) else {
        return decline();
    };
    let stream = page_content_read_with_limit(
        doc,
        page_id,
        MAX_CONTENT_BYTES,
        |id, stream, limit| pdf.with_bytes(id, stream, limit),
    )?;
    let (Ok(content), inline) = parse_complete_content_with_inline_images(&stream)? else {
        return decline();
    };
    if !inline.is_empty() {
        return decline();
    }
    let Ok(commands) = compile_page(pdf, &resources, &content.operations, stream.len()) else {
        return decline();
    };
    let mut output = BoundedPdfWriter::new(1024 * 1024);
    let result = serde_json::to_writer(&mut output, &commands);
    if output.limit_exceeded {
        return decline();
    }
    result?;
    Ok(output.bytes)
}

pub(crate) struct Resources<'a> {
    pub(crate) dictionary: Option<&'a Dictionary>,
    prefix: String,
    scope: ResourceScope<'a>,
}

impl<'a> Resources<'a> {
    pub(crate) fn page(doc: &'a Document, id: ObjectId) -> std::result::Result<Self, &'static str> {
        let object = resolve_inherited_object(doc, id, b"Resources")
            .map_err(|_| "missing page resources")?;
        Self::new(doc, object)
    }

    pub(crate) fn new(
        doc: &'a Document,
        object: Option<&'a Object>,
    ) -> std::result::Result<Self, &'static str> {
        let dictionary = object
            .map(|obj| resolved_dictionary(doc, obj).ok_or("invalid resources"))
            .transpose()?;
        let scope = resource_scope(doc, dictionary.into_iter());
        let colors = occurrence_color_space_scope(doc, &scope);
        if colors.unestablished || colors.remaps_default_gray || colors.remaps_default_rgb {
            return Err("page remaps default device color space");
        }
        Ok(Self {
            dictionary,
            scope,
            prefix: String::new(),
        })
    }

    pub(crate) fn xobject(
        &self,
        doc: &'a Document,
        name: &[u8],
    ) -> std::result::Result<(ObjectId, &'a Stream), &'static str> {
        let obj = self
            .scope
            .xobjects
            .get(name)
            .ok_or("unknown XObject resource")?;
        let (Some(id), stream) = resolve_stream_with_id(doc, obj).ok_or("invalid XObject")? else {
            return Err("direct XObject stream");
        };
        Ok((id, stream))
    }

    // A Form without its own resources inherits the caller's bindings on
    // each invocation. A distinct dictionary starts a new address space.
    pub(crate) fn form_scope(
        &self,
        doc: &'a Document,
        name: &[u8],
        stream: &'a Stream,
    ) -> std::result::Result<Option<Self>, &'static str> {
        let Ok(object) = stream.dict.get(b"Resources") else {
            return Ok(None);
        };
        if matches!(doc.resolved(object), Ok(Object::Null)) {
            return Ok(None);
        }
        let mut own = Self::new(doc, Some(object))?;
        own.prefix = format!("{}{}/", self.prefix, validate_resource_name(name)?);
        Ok(Some(own))
    }

    fn image_scope<'n>(
        doc: &'a Document,
        page: ObjectId,
        path: &'n [u8],
    ) -> std::result::Result<(Self, &'n [u8]), &'static str> {
        let mut resources = Self::page(doc, page)?;
        let mut components = path.split(|c| *c == b'/').peekable();
        for _ in 0..=MAX_FORM_DEPTH {
            let name = components.next().ok_or("missing resource name")?;
            validate_resource_name(name)?;
            if components.peek().is_none() {
                return Ok((resources, name));
            }
            let (_, stream) = resources.xobject(doc, name)?;
            if !matches!(stream.dict.get_deref(b"Subtype",doc), Ok(Object::Name(n)) if n==b"Form") {
                return Err("invalid image resource scope");
            }
            resources = resources
                .form_scope(doc, name, stream)?
                .ok_or("missing form resources")?;
        }
        Err("image resource path too deep")
    }

    pub(crate) fn graphics_state(
        &self,
        doc: &Document,
        name: &[u8],
    ) -> std::result::Result<ExtGStateUpdate, &'static str> {
        images::parse_ext_g_state(doc, &self.scope, name)
    }
}

fn validate_resource_name(name: &[u8]) -> std::result::Result<String, &'static str> {
    if name.is_empty()
        || name.contains(&b'/')
        || name.len() > images::MAX_VIEWER_IMAGE_RESOURCE_NAME_BYTES
    {
        return Err("image resource name length out of bounds");
    }
    let text = std::str::from_utf8(name).map_err(|_| "image resource name is not UTF-8")?;
    Ok(text.to_owned())
}

pub(crate) struct Form<'a> {
    pub(crate) bbox: [f64; 4],
    pub(crate) matrix: [f64; 6],
    pub(crate) operations: Vec<Operation>,
    pub(crate) bytes: usize,
    pub(crate) stream: &'a Stream,
}

impl<'a> Form<'a> {
    pub(crate) fn read<S: ByteSource>(
        pdf: &'a SourcePdf<S>,
        id: ObjectId,
        stream: &'a Stream,
        remaining: usize,
    ) -> std::result::Result<Self, &'static str> {
        let doc = &pdf.document;
        let dict = &stream.dict;
        if [b"Group".as_slice(), b"F", b"Ref"]
            .iter()
            .any(|key| images::has_non_null_entry(doc, dict, key))
        {
            return Err("unsupported form group or external stream");
        }
        if dict.has(b"FormType")
            && !matches!(
                dict.get_deref(b"FormType", doc),
                Ok(Object::Integer(1) | Object::Null)
            )
        {
            return Err("unsupported FormType");
        }
        let bbox = read_rect_values(doc, dict, b"BBox").ok_or("invalid form BBox")?;
        let m = read_form_matrix(doc, dict).ok_or("invalid form matrix")?;
        let loaded = pdf
            .with_bytes(id, stream, MAX_CONTENT_BYTES)
            .map_err(|_| "invalid form data")?;
        let bytes = decode_form_stream_with_limit(doc, &loaded, remaining)?;
        let (Ok(content), inline) =
            parse_complete_content_with_inline_images(&bytes).map_err(|_| "invalid form content")?
        else {
            return Err("incomplete form stream");
        };
        if !inline.is_empty() {
            return Err("inline image in form");
        }
        Ok(Self {
            bbox,
            matrix: [m.a, m.b, m.c, m.d, m.e, m.f],
            operations: content.operations,
            bytes: bytes.len(),
            stream,
        })
    }
}

fn resolve_dict_with_id<'a>(
    doc: &'a Document,
    obj: &'a Object,
) -> Option<(Option<ObjectId>, &'a Dictionary)> {
    let (id, dict) = doc.dereference(obj).ok()?;
    Some((id, dict.as_dict().ok()?))
}
const VIEWER_MAX_OCG_LIST_LEN: usize = 4_096;
const VIEWER_MAX_OCMD_GROUPS: usize = 256;

fn dict_has_non_null_entry(document: &Document, dict: &Dictionary, key: &[u8]) -> bool {
    match dict.get(key) {
        Err(_) => false,
        Ok(raw) => !matches!(document.resolved(raw), Ok(Object::Null)),
    }
}

fn intent_includes_view(document: &Document, dict: &Dictionary) -> bool {
    let Ok(raw) = dict.get(b"Intent") else {
        return true;
    };
    let Ok(resolved) = document.resolved(raw) else {
        return false;
    };
    match resolved {
        Object::Null => true,
        Object::Name(name) => name.as_slice() == b"View",
        Object::Array(items) => {
            if items.len() > 32 {
                return false;
            }
            let mut has_view = false;
            for item in items {
                let Ok(Object::Name(name)) = document.resolved(item) else {
                    return false;
                };
                if name.as_slice() == b"View" {
                    has_view = true;
                }
            }
            has_view
        }
        _ => false,
    }
}

fn read_ocg_ref_set(
    document: &Document,
    dict: &Dictionary,
    key: &[u8],
    required: bool,
) -> std::result::Result<HashSet<ObjectId>, &'static str> {
    let Ok(raw) = dict.get(key) else {
        return if required {
            Err("missing OC group array")
        } else {
            Ok(HashSet::new())
        };
    };
    let Ok(resolved) = document.resolved(raw) else {
        return Err("unreadable OC group array");
    };
    match resolved {
        Object::Null if !required => Ok(HashSet::new()),
        Object::Array(items) => {
            if items.len() > VIEWER_MAX_OCG_LIST_LEN {
                return Err("OC group array limit exceeded");
            }
            let mut refs = HashSet::with_capacity(items.len());
            for item in items {
                let Object::Reference(id) = item else {
                    return Err("non-reference entry in OC group array");
                };
                refs.insert(*id);
            }
            Ok(refs)
        }
        _ => Err("invalid OC group array"),
    }
}

struct ViewerOcState {
    base_off: bool,
    registered: HashSet<ObjectId>,
    on: HashSet<ObjectId>,
    off: HashSet<ObjectId>,
}

impl ViewerOcState {
    fn group_visible(&self, id: ObjectId) -> bool {
        if self.base_off {
            self.on.contains(&id)
        } else {
            !self.off.contains(&id)
        }
    }

    fn validate_ocg(
        &self,
        document: &Document,
        id: ObjectId,
        dict: &Dictionary,
    ) -> std::result::Result<(), &'static str> {
        let is_ocg = dict
            .get(b"Type")
            .ok()
            .and_then(|v| document.resolved(v).ok())
            .and_then(|v| v.as_name().ok())
            == Some(b"OCG".as_slice());
        if !is_ocg {
            return Err("invalid OCG dictionary");
        }
        if !self.registered.contains(&id) {
            return Err("unregistered OCG");
        }
        if dict_has_non_null_entry(document, dict, b"Usage") {
            return Err("OCG usage dictionary unsupported");
        }
        if !intent_includes_view(document, dict) {
            return Err("OCG intent unsupported");
        }
        Ok(())
    }
}

/// Fail-closed Optional Content evaluator for viewer Form XObjects.
/// Only consulted when a Form XObject carries a non-null `/OC` entry.
pub(crate) struct ViewerOptionalContent {
    state: std::result::Result<ViewerOcState, &'static str>,
}

impl ViewerOptionalContent {
    pub(crate) fn read(document: &Document) -> Self {
        Self {
            state: Self::parse(document),
        }
    }

    fn parse(document: &Document) -> std::result::Result<ViewerOcState, &'static str> {
        let catalog = document
            .catalog()
            .map_err(|_| "unreadable catalog for optional content")?;
        let raw_props = catalog
            .get(b"OCProperties")
            .map_err(|_| "missing catalog OCProperties")?;
        let props = match document.resolved(raw_props) {
            Ok(Object::Dictionary(dict)) => dict,
            _ => return Err("unreadable catalog OCProperties"),
        };
        let registered = read_ocg_ref_set(document, props, b"OCGs", true)?;
        let raw_default = props
            .get(b"D")
            .map_err(|_| "missing default OC configuration")?;
        let cfg = match document.resolved(raw_default) {
            Ok(Object::Dictionary(dict)) => dict,
            _ => return Err("unreadable default OC configuration"),
        };
        if dict_has_non_null_entry(document, cfg, b"AS") {
            return Err("OC usage application dictionaries unsupported");
        }
        if !intent_includes_view(document, cfg) {
            return Err("OC configuration intent unsupported");
        }
        let base_off = match cfg.get(b"BaseState") {
            Err(_) => false,
            Ok(raw) => match document.resolved(raw) {
                Ok(Object::Null) => false,
                Ok(Object::Name(name)) if name.as_slice() == b"ON" => false,
                Ok(Object::Name(name)) if name.as_slice() == b"OFF" => true,
                _ => return Err("unsupported OC BaseState"),
            },
        };
        let on = read_ocg_ref_set(document, cfg, b"ON", false)?;
        let off = read_ocg_ref_set(document, cfg, b"OFF", false)?;
        if on.iter().any(|id| off.contains(id)) {
            return Err("conflicting OC ON and OFF entries");
        }
        Ok(ViewerOcState {
            base_off,
            registered,
            on,
            off,
        })
    }

    pub(crate) fn form_visible(
        &self,
        document: &Document,
        stream_dict: &Dictionary,
    ) -> std::result::Result<bool, &'static str> {
        let Ok(raw_oc) = stream_dict.get(b"OC") else {
            return Ok(true);
        };
        if matches!(document.resolved(raw_oc), Ok(Object::Null)) {
            return Ok(true);
        }
        let oc = self.state.as_ref().map_err(|&reason| reason)?;
        let Some((oc_id, oc_dict)) = resolve_dict_with_id(document, raw_oc) else {
            return Err("unreadable form OC entry");
        };
        let oc_type = oc_dict
            .get(b"Type")
            .ok()
            .and_then(|v| document.resolved(v).ok())
            .and_then(|v| v.as_name().ok());
        match oc_type {
            Some(b"OCG") => {
                let Some(id) = oc_id else {
                    return Err("direct OCG dictionary unsupported");
                };
                oc.validate_ocg(document, id, oc_dict)?;
                Ok(oc.group_visible(id))
            }
            Some(b"OCMD") => {
                if dict_has_non_null_entry(document, oc_dict, b"VE") {
                    return Err("OCMD visibility expression unsupported");
                }
                let policy = match oc_dict.get(b"P") {
                    Err(_) => b"AnyOn".as_slice(),
                    Ok(raw) => match document.resolved(raw) {
                        Ok(Object::Null) => b"AnyOn".as_slice(),
                        Ok(Object::Name(name))
                            if matches!(
                                name.as_slice(),
                                b"AnyOn" | b"AllOn" | b"AnyOff" | b"AllOff"
                            ) =>
                        {
                            name.as_slice()
                        }
                        _ => return Err("unsupported OCMD policy"),
                    },
                };
                let raw_ocgs = oc_dict
                    .get(b"OCGs")
                    .map_err(|_| "missing OCMD OCGs entry")?;
                let mut groups = Vec::new();
                if let Some((Some(id), dict)) = resolve_dict_with_id(document, raw_ocgs) {
                    oc.validate_ocg(document, id, dict)?;
                    groups.push(id);
                } else if let Ok(Object::Array(items)) = document.resolved(raw_ocgs) {
                    if items.is_empty() || items.len() > VIEWER_MAX_OCMD_GROUPS {
                        return Err("invalid OCMD OCGs array length");
                    }
                    groups.reserve(items.len());
                    for item in items {
                        let Some((Some(id), dict)) = resolve_dict_with_id(document, item) else {
                            return Err("invalid OCMD OCGs element");
                        };
                        oc.validate_ocg(document, id, dict)?;
                        groups.push(id);
                    }
                } else {
                    return Err("ambiguous OCMD OCGs entry");
                }
                let mut shown = groups.iter().map(|&id| oc.group_visible(id));
                let visible = match policy {
                    b"AllOn" => shown.all(|on| on),
                    b"AnyOff" => shown.any(|on| !on),
                    b"AllOff" => shown.all(|on| !on),
                    _ => shown.any(|on| on),
                };
                Ok(visible)
            }
            _ => Err("unsupported form OC type"),
        }
    }
}
