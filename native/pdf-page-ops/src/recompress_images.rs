//! Recompresses the JPEG images that pages draw, leaving everything else as it
//! is. Images are sized from their largest placement and retain their object
//! number and stream unless a new encoding saves enough bytes.
//!
//! Only images whose size is known from page content are touched. An image
//! that an annotation appearance, a pattern or a Type 3 glyph also draws
//! keeps its bytes, and so does one drawn by content that cannot be read.

use super::*;
use crate::page_geometry::resolve_page_user_unit;
use crate::split_pages::PdfMatrix;
use serde::Serialize;
use std::collections::BTreeSet;

const MAX_CONTENT_BYTES: usize = 64 * 1024 * 1024;
const MAX_IMAGE_STREAM_BYTES: usize = 256 * 1024 * 1024;
const MAX_FORM_DEPTH: usize = 32;
/// Maximum number of resource-graph nodes pinning traversals inspect across a
/// document before failing safe by leaving every candidate image untouched.
const MAX_PIN_TRAVERSAL_NODES: usize = 8192;
/// An image is shrunk only when it holds this much more resolution than the
/// target, so a near miss is not resampled for little gain.
const DOWNSAMPLE_ABOVE_TARGET: f64 = 1.2;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RecompressImagesFile {
    /// Resolution an image needs at the largest size it is drawn.
    pub(crate) target_dpi: f64,
    pub(crate) quality: u8,
    /// A new encoding is kept only when its bytes are at most this fraction
    /// of the image's current bytes.
    pub(crate) max_byte_ratio: f64,
    /// One-based pages whose exclusive images are left alone. Their content
    /// and surviving annotation appearances are still walked so shared images
    /// keep the resolution, pinning, and color-space constraints those pages
    /// require.
    #[serde(default, deserialize_with = "deserialize_collection")]
    pub(crate) skip_pages: Vec<u32>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum ImageOutcome {
    Recompressed,
    NotSmaller,
    Unsupported,
}

pub(crate) fn read_recompress_images_file(path: &Path) -> Result<RecompressImagesFile> {
    validate_recompress_images(read_json_sidecar(path, "recompress-images instructions")?)
}

fn validate_recompress_images(instructions: RecompressImagesFile) -> Result<RecompressImagesFile> {
    if !(instructions.max_byte_ratio > 0.0 && instructions.max_byte_ratio <= 1.0) {
        return Err("recompress-images maxByteRatio must be in (0, 1]".into());
    }
    if !(instructions.target_dpi.is_finite() && instructions.target_dpi >= 36.0) {
        return Err("recompress-images targetDpi must be at least 36".into());
    }
    if !(1..=100).contains(&instructions.quality) {
        return Err("recompress-images quality must be in 1..=100".into());
    }
    Ok(instructions)
}

/// Default color space mappings (`/DefaultRGB`, `/DefaultGray`, `/DefaultCMYK`)
/// active in a page or Form resource context (ISO 32000-1 §8.6.5.6).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct DefaultColorSpaces(u8);

impl DefaultColorSpaces {
    const RGB: u8 = 1 << 0;
    const GRAY: u8 = 1 << 1;
    const CMYK: u8 = 1 << 2;

    fn merge(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    fn has_rgb(self) -> bool {
        self.0 & Self::RGB != 0
    }

    fn has_gray(self) -> bool {
        self.0 & Self::GRAY != 0
    }

    #[cfg(test)]
    fn has_cmyk(self) -> bool {
        self.0 & Self::CMYK != 0
    }
}

/// What the walk learns about one image.
#[derive(Default)]
struct ImageUse {
    /// Largest fraction of the stored pixels any placement needs, per axis
    /// taken at the target resolution.
    needed_scale: f64,
    pages: BTreeSet<u32>,
    /// Default color spaces active at any placement of this image.
    default_spaces: DefaultColorSpaces,
}

enum PinItem {
    Object(ObjectId),
    Dict(Dictionary),
}

struct ImageWalk<'a> {
    incremental: &'a IncrementalDocument,
    structural: Option<StructuralSource<'a>>,
    target_dpi: f64,
    max_pin_nodes: usize,
    uses: HashMap<ObjectId, ImageUse>,
    /// Images drawn somewhere this walk could not follow; they keep their bytes.
    pinned: HashSet<ObjectId>,
    /// Shared visited set across all pinning traversals in the document.
    pin_visited: HashSet<ObjectId>,
    /// Total nodes popped across all pinning traversals in the document.
    pin_nodes_visited: usize,
    /// Set when pinning traversals exceed `max_pin_nodes`; fail-safe leaves
    /// every candidate untouched so unwalked references cannot be degraded.
    pin_budget_exceeded: bool,
}

impl ImageWalk<'_> {
    fn document(&self) -> &Document {
        &self.incremental.previous_document
    }

    fn decoded_stream(&self, id: ObjectId, limit: usize) -> Option<Vec<u8>> {
        self.incremental
            .read_base_stream_bounded(self.structural, id, limit)
            .ok()
            .flatten()
    }

    fn resolved_dict(&self, object: &Object) -> Option<Dictionary> {
        let (_, object) = self.document().dereference(object).ok()?;
        match object {
            Object::Dictionary(dict) => Some(dict.clone()),
            Object::Stream(stream) => Some(stream.dict.clone()),
            _ => None,
        }
    }

    fn has_present_entry(&self, dict: &Dictionary, key: &[u8]) -> bool {
        let Ok(value) = dict.get(key) else {
            return false;
        };
        !matches!(
            self.document().dereference(value),
            Ok((_, Object::Null)) | Err(_)
        )
    }

    fn default_color_spaces(&self, resources: Option<&Dictionary>) -> DefaultColorSpaces {
        let Some(color_spaces) = resources
            .and_then(|resources| resources.get(b"ColorSpace").ok())
            .and_then(|spaces| self.resolved_dict(spaces))
        else {
            return DefaultColorSpaces::default();
        };
        let mut flags = 0u8;
        if self.has_present_entry(&color_spaces, b"DefaultRGB") {
            flags |= DefaultColorSpaces::RGB;
        }
        if self.has_present_entry(&color_spaces, b"DefaultGray") {
            flags |= DefaultColorSpaces::GRAY;
        }
        if self.has_present_entry(&color_spaces, b"DefaultCMYK") {
            flags |= DefaultColorSpaces::CMYK;
        }
        DefaultColorSpaces(flags)
    }

    fn enqueue_object_or_dict(entry: &Object, pending: &mut Vec<PinItem>) {
        match entry {
            Object::Reference(id) => pending.push(PinItem::Object(*id)),
            Object::Dictionary(dict) => pending.push(PinItem::Dict(dict.clone())),
            _ => {}
        }
    }

    fn enqueue_dict_entries(&self, dict: &Dictionary, key: &[u8], pending: &mut Vec<PinItem>) {
        let Some(entries) = dict
            .get(key)
            .ok()
            .and_then(|value| self.resolved_dict(value))
        else {
            return;
        };
        for (_, entry) in entries.iter() {
            Self::enqueue_object_or_dict(entry, pending);
        }
    }

    fn font_may_draw_resources(&self, entry: &Object) -> bool {
        let Some(font) = self.resolved_dict(entry) else {
            return false;
        };
        font.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Type3")
            || font.has(b"CharProcs")
            || font.has(b"Resources")
    }

    fn enqueue_font_entry(&self, entry: &Object, pending: &mut Vec<PinItem>) {
        if self.font_may_draw_resources(entry) {
            Self::enqueue_object_or_dict(entry, pending);
        }
    }

    fn enqueue_holder_edges(&self, dict: &Dictionary, pending: &mut Vec<PinItem>) {
        if let Ok(resources) = dict.get(b"Resources") {
            Self::enqueue_object_or_dict(resources, pending);
        }
        for key in [
            b"XObject".as_slice(),
            b"Pattern",
            b"ExtGState",
            b"CharProcs",
        ] {
            self.enqueue_dict_entries(dict, key, pending);
        }
        if let Ok(font_entry) = dict.get(b"Font") {
            match self
                .document()
                .dereference(font_entry)
                .ok()
                .map(|(_, obj)| obj)
            {
                Some(Object::Dictionary(fonts)) => {
                    for (_, entry) in fonts.iter() {
                        self.enqueue_font_entry(entry, pending);
                    }
                }
                // ExtGState `/Font [font_ref size]` can select a Type 3 font.
                Some(Object::Array(font_spec)) => {
                    if let Some(entry) = font_spec.first() {
                        self.enqueue_font_entry(entry, pending);
                    }
                }
                _ => {}
            }
        }
        if let Ok(smask) = dict.get(b"SMask") {
            match smask {
                Object::Dictionary(smask_dict) => pending.push(PinItem::Dict(smask_dict.clone())),
                // Only soft-mask dictionaries (from ExtGState), not Image /SMask streams.
                Object::Reference(_) => {
                    if let Ok((Some(id), Object::Dictionary(_))) =
                        self.document().dereference(smask)
                    {
                        pending.push(PinItem::Object(id));
                    }
                }
                _ => {}
            }
        }
        if let Ok(group_form) = dict.get(b"G") {
            match group_form {
                Object::Reference(_) => {
                    if let Ok((Some(id), Object::Stream(_))) =
                        self.document().dereference(group_form)
                    {
                        pending.push(PinItem::Object(id));
                    }
                }
                Object::Dictionary(group_dict) => pending.push(PinItem::Dict(group_dict.clone())),
                _ => {}
            }
        }
    }

    /// Bounded worklist with one shared visited set over `/XObject`,
    /// `/Pattern`, Type 3 `/Font` `/CharProcs`, and `/ExtGState` `/SMask` `/G`.
    /// When the graph exceeds `max_pin_nodes`, pins every reachable object seen
    /// or queued so far and marks the walk fail-safe so unwalked references are
    /// never degraded.
    fn pin_items(&mut self, mut pending: Vec<PinItem>) {
        if self.pin_budget_exceeded {
            for item in pending {
                if let PinItem::Object(id) = item {
                    self.pinned.insert(id);
                }
            }
            return;
        }
        while let Some(item) = pending.pop() {
            if self.pin_nodes_visited >= self.max_pin_nodes {
                self.pin_budget_exceeded = true;
                if let PinItem::Object(id) = item {
                    self.pinned.insert(id);
                }
                for remaining in pending {
                    if let PinItem::Object(id) = remaining {
                        self.pinned.insert(id);
                    }
                }
                break;
            }
            let dict = match item {
                PinItem::Object(id) => {
                    if !self.pin_visited.insert(id) {
                        continue;
                    }
                    self.pin_nodes_visited += 1;
                    self.pinned.insert(id);
                    match self.document().get_object(id) {
                        Ok(Object::Dictionary(dict)) => dict.clone(),
                        Ok(Object::Stream(stream)) => stream.dict.clone(),
                        _ => continue,
                    }
                }
                PinItem::Dict(dict) => {
                    self.pin_nodes_visited += 1;
                    dict
                }
            };
            self.enqueue_holder_edges(&dict, &mut pending);
        }
    }

    fn pin_all(&mut self, xobjects: Option<&Dictionary>) {
        let mut pending = Vec::new();
        for (_, entry) in xobjects.into_iter().flat_map(Dictionary::iter) {
            Self::enqueue_object_or_dict(entry, &mut pending);
        }
        self.pin_items(pending);
    }

    /// When a Type 3 font on a page or walkable Form omits its own `/Resources`,
    /// its `/CharProcs` resolve named XObjects from the enclosing `/Resources`
    /// (ISO 32000-1 §9.6.5). Inspect those streams so referenced images are pinned.
    fn enqueue_inherited_stream_xobjects(
        &self,
        stream_id: ObjectId,
        parent_xobjects: Option<&Dictionary>,
        pending: &mut Vec<PinItem>,
    ) {
        let Some(xobjects) = parent_xobjects else {
            return;
        };
        let Some(bytes) = self.decoded_stream(stream_id, MAX_CONTENT_BYTES) else {
            for (_, entry) in xobjects.iter() {
                Self::enqueue_object_or_dict(entry, pending);
            }
            return;
        };
        let Ok(Ok(content)) = parse_content(&bytes) else {
            for (_, entry) in xobjects.iter() {
                Self::enqueue_object_or_dict(entry, pending);
            }
            return;
        };
        for operation in &content.operations {
            if operation.operator == "Do" {
                if let Some(entry) = operation
                    .operands
                    .first()
                    .and_then(|name| name.as_name().ok())
                    .and_then(|name| xobjects.get(name).ok())
                {
                    Self::enqueue_object_or_dict(entry, pending);
                }
            }
        }
    }

    /// Pins what patterns, Type 3 fonts, and ExtGState soft masks in `resources`
    /// can draw.
    fn pin_non_content_resources(
        &mut self,
        resources: Option<&Dictionary>,
        parent_xobjects: Option<&Dictionary>,
    ) {
        let Some(resources) = resources else {
            return;
        };
        let mut pending = Vec::new();
        for key in [b"Pattern".as_slice(), b"ExtGState"] {
            self.enqueue_dict_entries(resources, key, &mut pending);
        }
        if let Some(fonts) = resources
            .get(b"Font")
            .ok()
            .and_then(|entries| self.resolved_dict(entries))
        {
            for (_, entry) in fonts.iter() {
                if !self.font_may_draw_resources(entry) {
                    continue;
                }
                Self::enqueue_object_or_dict(entry, &mut pending);
                if let Some(font) = self.resolved_dict(entry) {
                    let has_own_xobjects = font
                        .get(b"Resources")
                        .ok()
                        .and_then(|res| self.resolved_dict(res))
                        .and_then(|res| {
                            res.get(b"XObject").ok().and_then(|x| self.resolved_dict(x))
                        })
                        .is_some();
                    if !has_own_xobjects {
                        if let Some(char_procs) = font
                            .get(b"CharProcs")
                            .ok()
                            .and_then(|procs| self.resolved_dict(procs))
                        {
                            for (_, proc_entry) in char_procs.iter() {
                                if let Ok(stream_id) = proc_entry.as_reference() {
                                    self.enqueue_inherited_stream_xobjects(
                                        stream_id,
                                        parent_xobjects,
                                        &mut pending,
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
        self.pin_items(pending);
    }

    /// Pins what the page's annotation appearances draw, in every state.
    fn pin_annotation_appearances(&mut self, page_id: ObjectId) {
        let document = self.document();
        let annotations = document
            .get_dictionary(page_id)
            .and_then(|page| page.get(b"Annots"))
            .and_then(|annotations| document.dereference(annotations))
            .and_then(|(_, annotations)| annotations.as_array())
            .cloned()
            .unwrap_or_default();
        let mut pending = Vec::new();
        for annotation in &annotations {
            let appearances = self
                .resolved_dict(annotation)
                .and_then(|annotation| self.resolved_dict(annotation.get(b"AP").ok()?));
            for (_, appearance) in appearances.iter().flat_map(Dictionary::iter) {
                match appearance {
                    Object::Reference(id) => match document.get_object(*id) {
                        Ok(Object::Dictionary(states)) => {
                            for (_, state) in states.iter() {
                                Self::enqueue_object_or_dict(state, &mut pending);
                            }
                        }
                        _ => pending.push(PinItem::Object(*id)),
                    },
                    Object::Dictionary(states) => {
                        for (_, state) in states.iter() {
                            Self::enqueue_object_or_dict(state, &mut pending);
                        }
                    }
                    _ => {}
                }
            }
        }
        self.pin_items(pending);
    }

    fn walk_page(&mut self, page_number: u32, page_id: ObjectId) -> Result<()> {
        let resources = page_resources(self.document(), page_id).ok();
        let xobjects = page_xobjects(self.document(), page_id)?;
        let default_spaces = self.default_color_spaces(resources.as_ref());
        self.pin_non_content_resources(resources.as_ref(), xobjects.as_ref());
        self.pin_annotation_appearances(page_id);
        let mut bytes = Vec::new();
        for id in self.document().get_page_contents(page_id) {
            let Some(content) = MAX_CONTENT_BYTES
                .checked_sub(bytes.len() + 1)
                .and_then(|remaining| self.decoded_stream(id, remaining))
            else {
                self.pin_all(xobjects.as_ref());
                return Ok(());
            };
            bytes.extend_from_slice(&content);
            bytes.push(b'\n');
        }
        let unit = resolve_page_user_unit(self.document(), page_id)?;
        self.walk_content(
            page_number,
            &bytes,
            xobjects.as_ref(),
            default_spaces,
            PdfMatrix::from_values([unit, 0.0, 0.0, unit, 0.0, 0.0]),
            &mut Vec::new(),
        )
    }

    fn walk_content(
        &mut self,
        page_number: u32,
        bytes: &[u8],
        xobjects: Option<&Dictionary>,
        default_spaces: DefaultColorSpaces,
        start: PdfMatrix,
        forms: &mut Vec<ObjectId>,
    ) -> Result<()> {
        let Ok(content) = parse_content(bytes)? else {
            self.pin_all(xobjects);
            return Ok(());
        };
        let mut placement = start;
        let mut saved = Vec::new();
        for operation in &content.operations {
            match operation.operator.as_str() {
                "q" => saved.push(placement),
                "Q" => placement = saved.pop().unwrap_or(start),
                "cm" => match PdfMatrix::from_operation(operation) {
                    Some(matrix) => placement = placement.concat(matrix),
                    None => {
                        self.pin_all(xobjects);
                        return Ok(());
                    }
                },
                "Do" => {
                    let id = operation
                        .operands
                        .first()
                        .and_then(|name| name.as_name().ok())
                        .and_then(|name| xobjects?.get(name).ok())
                        .and_then(|entry| entry.as_reference().ok());
                    if let Some(id) = id {
                        self.draw(page_number, id, placement, xobjects, default_spaces, forms)?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn draw(
        &mut self,
        page_number: u32,
        id: ObjectId,
        placement: PdfMatrix,
        parent_xobjects: Option<&Dictionary>,
        parent_defaults: DefaultColorSpaces,
        forms: &mut Vec<ObjectId>,
    ) -> Result<()> {
        let Ok(stream) = self.document().get_object(id).and_then(Object::as_stream) else {
            return Ok(());
        };
        let subtype = stream.dict.get(b"Subtype").and_then(Object::as_name).ok();
        if subtype == Some(b"Image") {
            let size = |key: &[u8]| {
                stream
                    .dict
                    .get(key)
                    .and_then(Object::as_i64)
                    .ok()
                    .filter(|value| *value > 0)
            };
            let (Some(width), Some(height)) = (size(b"Width"), size(b"Height")) else {
                self.pinned.insert(id);
                return Ok(());
            };
            // The unit square maps to the two sides of the drawn image.
            let drawn_width = placement.a.hypot(placement.b) / 72.0 * self.target_dpi;
            let drawn_height = placement.c.hypot(placement.d) / 72.0 * self.target_dpi;
            let needed = (drawn_width / width as f64).max(drawn_height / height as f64);
            if !needed.is_finite() {
                self.pinned.insert(id);
                return Ok(());
            }
            let usage = self.uses.entry(id).or_default();
            usage.needed_scale = usage.needed_scale.max(needed);
            usage.pages.insert(page_number);
            usage.default_spaces = usage.default_spaces.merge(parent_defaults);
            return Ok(());
        }
        if subtype != Some(b"Form") || forms.contains(&id) {
            return Ok(());
        }
        let own_resources = stream
            .dict
            .get(b"Resources")
            .ok()
            .and_then(|resources| self.resolved_dict(resources));
        // A form without its own resources uses those of what draws it.
        let xobjects = match &own_resources {
            Some(resources) => resources
                .get(b"XObject")
                .ok()
                .and_then(|xobjects| self.resolved_dict(xobjects)),
            None => parent_xobjects.cloned(),
        };
        let form_defaults =
            parent_defaults.merge(self.default_color_spaces(own_resources.as_ref()));
        let matrix = stream
            .dict
            .get(b"Matrix")
            .ok()
            .and_then(|matrix| self.document().dereference(matrix).ok())
            .and_then(|(_, matrix)| matrix.as_array().ok())
            .map(|values| {
                let values = values
                    .iter()
                    .map(|value| object_to_f64(value).ok())
                    .collect::<Option<Vec<_>>>()?;
                Some(PdfMatrix::from_values(values.try_into().ok()?))
            })
            .unwrap_or(Some(PdfMatrix::IDENTITY))
            .filter(|_| forms.len() < MAX_FORM_DEPTH);
        self.pin_non_content_resources(own_resources.as_ref(), xobjects.as_ref());
        let (Some(matrix), Some(content)) = (matrix, self.decoded_stream(id, MAX_CONTENT_BYTES))
        else {
            self.pin_all(xobjects.as_ref());
            return Ok(());
        };
        forms.push(id);
        let result = self.walk_content(
            page_number,
            &content,
            xobjects.as_ref(),
            form_defaults,
            placement.concat(matrix),
            forms,
        );
        forms.pop();
        result
    }
}

/// A JPEG this pass can rewrite without changing how it is decoded.
struct JpegCandidate {
    bytes: Vec<u8>,
    /// Its color space reads one component.
    gray_space: bool,
    icc_space: bool,
}

/// The image's stored bytes when it is a JPEG this pass can rewrite without
/// changing how it is decoded: 8-bit gray or RGB, no decode parameters, no
/// decode array, and no mask whose samples must line up with its own.
fn jpeg_candidate(
    incremental: &IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
    id: ObjectId,
) -> Result<Option<JpegCandidate>> {
    let document = &incremental.previous_document;
    let stream = document.get_object(id)?.as_stream()?;
    let dict = &stream.dict;
    let resolved = |key: &[u8]| {
        dict.get(key)
            .ok()
            .and_then(|value| document.dereference(value).ok())
            .map(|(_, value)| value.clone())
    };
    let filter_is_dct = match resolved(b"Filter") {
        Some(Object::Name(name)) => name == b"DCTDecode",
        Some(Object::Array(filters)) => {
            filters.len() == 1 && filters[0].as_name().ok() == Some(b"DCTDecode")
        }
        _ => false,
    };
    let color_space = resolved(b"ColorSpace");
    let icc_space = matches!(&color_space, Some(Object::Array(space)) if space.first().and_then(|name| name.as_name().ok()) == Some(b"ICCBased"));
    let components = match color_space {
        Some(Object::Name(name)) if name == b"DeviceRGB" => Some(3),
        Some(Object::Name(name)) if name == b"DeviceGray" => Some(1),
        Some(Object::Array(space))
            if space.first().and_then(|name| name.as_name().ok()) == Some(b"ICCBased") =>
        {
            space
                .get(1)
                .and_then(|profile| document.dereference(profile).ok())
                .and_then(|(_, profile)| profile.as_stream().ok())
                .and_then(|profile| profile.dict.get(b"N").and_then(Object::as_i64).ok())
                .filter(|components| *components == 1 || *components == 3)
        }
        _ => None,
    };
    let matte = resolved(b"SMask")
        .and_then(|mask| mask.as_stream().ok().map(|mask| mask.dict.has(b"Matte")))
        .unwrap_or(false);
    let supported = filter_is_dct
        && components.is_some()
        && !matte
        && resolved(b"BitsPerComponent").and_then(|bits| bits.as_i64().ok()) == Some(8)
        && !dict.has(b"DecodeParms")
        && !dict.has(b"Decode")
        && !dict.has(b"Mask")
        && !dict.has(b"ImageMask");
    if !supported {
        return Ok(None);
    }
    let bytes = if !incremental.unavailable_base_streams.contains(&id) {
        stream.content.clone()
    } else if let Some(source) = structural {
        // An image the source cannot give back keeps its bytes.
        let Ok(bytes) = source.raw_stream(id, MAX_IMAGE_STREAM_BYTES) else {
            return Ok(None);
        };
        bytes
    } else {
        return Ok(None);
    };
    Ok(Some(JpegCandidate {
        bytes,
        gray_space: components == Some(1),
        icc_space,
    }))
}

pub(crate) fn write_recompress_images_path(
    input_path: &Path,
    output_path: &Path,
    instructions: &RecompressImagesFile,
) -> Result<()> {
    let (source, mut incremental) = SourcePdf::open_append_base_path(input_path)?;
    let structural = Some(&source as StructuralSource);
    let report = recompress_images_in(&mut incremental, structural, instructions)?;
    if report.changed {
        let revision_bytes = build_incremental_revision(&mut incremental)?;
        let expected_object_ids = collect_incremental_append_object_ids(&incremental);
        with_staged_incremental_output(input_path, output_path, |staged_output_path| {
            write_incremental_revision(
                staged_output_path,
                &incremental,
                &revision_bytes,
                &expected_object_ids,
            )
        })?;
    }
    serde_json::to_writer(std::io::stdout().lock(), &report.json)?;
    Ok(())
}

/// The browser's `recompressImages`: the revision `write_recompress_images_path`
/// appends, empty when no image got smaller, and the report it prints.
#[cfg(any(test, all(target_family = "wasm", target_os = "unknown")))]
pub(crate) fn recompress_images_bytes(data: &[u8], instructions: &[u8]) -> Result<ReportedBytes> {
    let instructions = validate_recompress_images(parse_json_sidecar_bytes(
        instructions,
        "recompress-images instructions",
    )?)?;
    let (source, mut incremental) = incremental_from_bytes(data)?;
    let report = recompress_images_in(
        &mut incremental,
        Some(&source as StructuralSource),
        &instructions,
    )?;
    Ok(ReportedBytes {
        page_count: page_count(&incremental.previous_document),
        data: if report.changed {
            appended_revision_bytes(&mut incremental)?
        } else {
            Vec::new()
        },
        report: serde_json::to_vec(&report.json)?,
    })
}

/// Streaming host-file `recompress-images`: opens `source` by range, appends
/// the revision via `write` when any image got smaller, and returns `(page_count, report_json)`.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
pub(crate) fn recompress_images_to_source<S: ByteSource>(
    source: S,
    len: u64,
    instructions: &[u8],
    write: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<(u32, Vec<u8>)> {
    let instructions = validate_recompress_images(parse_json_sidecar_bytes(
        instructions,
        "recompress-images instructions",
    )?)?;
    let mut pdf = SourcePdf::open_append_base(source, len)
        .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
    let mut incremental = pdf
        .take_append_base()
        .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
    let report = recompress_images_in(
        &mut incremental,
        Some(&pdf as StructuralSource),
        &instructions,
    )?;
    let pages = page_count(&incremental.previous_document);
    if report.changed {
        let revision = build_incremental_revision(&mut incremental)?;
        let expected_object_ids = collect_incremental_append_object_ids(&incremental);
        validate_incremental_append_bytes(
            &revision,
            len,
            incremental.previous_xref_start(),
            &expected_object_ids,
        )?;
        validate_incremental_append_bytes(
            &write(&revision)?,
            len,
            incremental.previous_xref_start(),
            &expected_object_ids,
        )?;
    }
    Ok((pages, serde_json::to_vec(&report.json)?))
}

/// A pass's JSON report and whether it left anything to append.
pub(crate) struct PassReport {
    pub(crate) json: serde_json::Value,
    pub(crate) changed: bool,
}

fn recompress_images_in(
    incremental: &mut IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
    instructions: &RecompressImagesFile,
) -> Result<PassReport> {
    recompress_images_with_pin_budget(
        incremental,
        structural,
        instructions,
        MAX_PIN_TRAVERSAL_NODES,
    )
}

fn recompress_images_with_pin_budget(
    incremental: &mut IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
    instructions: &RecompressImagesFile,
    max_pin_nodes: usize,
) -> Result<PassReport> {
    assert_plaintext_base(
        incremental.get_prev_documents(),
        "Encrypted PDFs are not supported by native page ops",
    )?;
    let resolver = PageTreeResolver::new(&incremental.previous_document)?;
    let skipped: HashSet<u32> = instructions.skip_pages.iter().copied().collect();
    let mut walk = ImageWalk {
        incremental: &*incremental,
        structural,
        target_dpi: instructions.target_dpi,
        max_pin_nodes,
        uses: HashMap::new(),
        pinned: HashSet::new(),
        pin_visited: HashSet::new(),
        pin_nodes_visited: 0,
        pin_budget_exceeded: false,
    };
    // Walk every page (including skipPages) so shared images keep the largest
    // needed_scale, default color space constraints, and annotation/resource
    // pins from skipped pages. Candidate eligibility is filtered below.
    for page_number in 1..=resolver.page_count() {
        let page_id = resolver.page_id(&incremental.previous_document, page_number)?;
        walk.walk_page(page_number, page_id)?;
    }
    let ImageWalk {
        uses,
        pinned,
        pin_budget_exceeded,
        ..
    } = walk;
    let mut uses: Vec<_> = if pin_budget_exceeded {
        Vec::new()
    } else {
        uses.into_iter()
            .filter(|(id, usage)| {
                !pinned.contains(id) && usage.pages.iter().any(|page| !skipped.contains(page))
            })
            .collect()
    };
    uses.sort_by_key(|(id, _)| *id);

    let mut reports = Vec::with_capacity(uses.len());
    let mut pages = BTreeSet::new();
    for (id, usage) in uses {
        let (outcome, source_bytes, new_bytes) =
            recompress_image(incremental, structural, id, &usage, instructions)?;
        if outcome == ImageOutcome::Recompressed {
            pages.extend(usage.pages.iter().copied());
        }
        reports.push(serde_json::json!({
            "objectNumber": id.0, "outcome": outcome,
            "sourceBytes": source_bytes, "recompressedBytes": new_bytes,
        }));
    }

    let changed = !pages.is_empty();
    if changed {
        incremental.new_document.version = incremental.get_prev_documents().version.clone();
    }
    Ok(PassReport {
        json: serde_json::json!({
            "format": "evb-pdf-recompress-images",
            "images": reports,
            "pages": pages,
        }),
        changed,
    })
}

fn recompress_image(
    incremental: &mut IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
    id: ObjectId,
    usage: &ImageUse,
    instructions: &RecompressImagesFile,
) -> Result<(ImageOutcome, u64, u64)> {
    let Some(source) = jpeg_candidate(incremental, structural, id)? else {
        return Ok((ImageOutcome::Unsupported, 0, 0));
    };
    let source_bytes = source.bytes.len() as u64;
    let stream = incremental.previous_document.get_object(id)?.as_stream()?;
    // A dimension that is absent or no positive u32 cannot be resampled.
    let stored = |key: &[u8]| {
        let value = stream.dict.get(key).and_then(Object::as_i64).ok()?;
        u32::try_from(value).ok().filter(|value| *value > 0)
    };
    let (Some(width), Some(height)) = (stored(b"Width"), stored(b"Height")) else {
        return Ok((ImageOutcome::Unsupported, source_bytes, 0));
    };
    let scale = if usage.needed_scale * DOWNSAMPLE_ABOVE_TARGET < 1.0 {
        usage.needed_scale
    } else {
        1.0
    };
    let target = |size: u32| ((size as f64 * scale).ceil() as u32).clamp(1, size);
    let recompressed = evb_image_codecs::recompress_jpeg(
        &source.bytes,
        target(width),
        target(height),
        instructions.quality,
        evb_image_codecs::DEFAULT_MAX_IMAGE_PIXELS,
    );
    // A gray color space over a color JPEG is read differently by viewers;
    // such an image keeps its bytes. Likewise, a neutral RGB image under an
    // ICC profile, /DefaultRGB, or /DefaultGray cannot be converted to
    // /DeviceGray without changing its rendered color, and a one-component JPEG
    // must never be paired with /DeviceRGB.
    let keep_three_components = !source.gray_space
        && (source.icc_space || usage.default_spaces.has_rgb() || usage.default_spaces.has_gray());
    let Some(recompressed) = recompressed.ok().filter(|jpeg| {
        (!source.gray_space || jpeg.grayscale) && (!keep_three_components || !jpeg.grayscale)
    }) else {
        return Ok((ImageOutcome::Unsupported, source_bytes, 0));
    };
    let new_bytes = recompressed.data.len() as u64;
    if new_bytes as f64 > source_bytes as f64 * instructions.max_byte_ratio {
        return Ok((ImageOutcome::NotSmaller, source_bytes, new_bytes));
    }

    let mut dict = stream.dict.clone();
    dict.set("Width", i64::from(recompressed.width));
    dict.set("Height", i64::from(recompressed.height));
    if recompressed.grayscale && !source.gray_space {
        dict.set("ColorSpace", Object::Name(b"DeviceGray".to_vec()));
    }
    let mut replacement = Stream::new(dict, recompressed.data);
    replacement.allows_compression = false;
    incremental
        .new_document
        .set_object(id, Object::Stream(replacement));
    Ok((ImageOutcome::Recompressed, source_bytes, new_bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::dictionary;

    fn minimal_jpeg() -> Vec<u8> {
        let mut bytes = Vec::new();
        jpeg_encoder::Encoder::new(&mut bytes, 85)
            .encode(
                &[120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120],
                2,
                2,
                jpeg_encoder::ColorType::Rgb,
            )
            .unwrap();
        bytes
    }

    fn save_document(mut document: Document) -> Vec<u8> {
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();
        bytes
    }

    fn add_jpeg_image(document: &mut Document) -> ObjectId {
        let mut stream = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 2,
                "Height" => 2,
                "BitsPerComponent" => 8,
                "Filter" => "DCTDecode",
                "ColorSpace" => "DeviceRGB",
            },
            minimal_jpeg(),
        );
        stream.allows_compression = false;
        document.add_object(stream)
    }

    fn finalize_single_page(document: &mut Document, page: ObjectId, pages: ObjectId) {
        document.set_object(
            pages,
            dictionary! {
                "Type" => "Pages",
                "Count" => 1,
                "Kids" => vec![Object::Reference(page)],
            },
        );
        let catalog = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages,
        });
        document.trailer.set("Root", catalog);
    }

    #[test]
    fn pin_traversal_budget_exceeded_pins_seen_and_marks_fail_safe() {
        let mut document = Document::with_version("1.7");
        let pages = document.new_object_id();
        let hidden_image = add_jpeg_image(&mut document);
        let other_image = add_jpeg_image(&mut document);
        // Build a 6-Form chain ending at hidden_image inside a Stamp annotation.
        let mut current = hidden_image;
        let mut chain = Vec::new();
        for _ in 0..6 {
            let form = document.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                    "Resources" => dictionary! { "XObject" => dictionary! { "Next" => current } },
                },
                b"/Next Do\n".to_vec(),
            ));
            chain.push(form);
            current = form;
        }
        let annot = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Stamp",
            "Rect" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "AP" => dictionary! { "N" => current },
        });
        let contents = document.add_object(Stream::new(
            dictionary! {},
            b"q 72 0 0 72 0 0 cm /Hidden Do Q q 72 0 0 72 100 0 cm /Other Do Q\n".to_vec(),
        ));
        let page = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages,
            "MediaBox" => vec![0.into(), 0.into(), 400.into(), 400.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! { "Hidden" => hidden_image, "Other" => other_image },
            },
            "Contents" => contents,
            "Annots" => vec![Object::Reference(annot)],
        });
        finalize_single_page(&mut document, page, pages);

        let bytes = save_document(document);
        let (source, mut incremental) = incremental_from_bytes(&bytes).unwrap();
        let mut walk = ImageWalk {
            incremental: &incremental,
            structural: Some(&source as StructuralSource),
            target_dpi: 72.0,
            max_pin_nodes: 3,
            uses: HashMap::new(),
            pinned: HashSet::new(),
            pin_visited: HashSet::new(),
            pin_nodes_visited: 0,
            pin_budget_exceeded: false,
        };
        walk.walk_page(1, page).unwrap();

        assert!(walk.pin_budget_exceeded);
        // The outermost Form (reachable before hitting budget) was pinned.
        assert!(walk.pinned.contains(&current));
        // Both page images were recorded in `uses`, and fail-safe prevents
        // degrading either one because unwalked references exist.
        assert!(walk.uses.contains_key(&hidden_image));
        assert!(walk.uses.contains_key(&other_image));
        drop(walk);

        let report = recompress_images_with_pin_budget(
            &mut incremental,
            Some(&source as StructuralSource),
            &RecompressImagesFile {
                target_dpi: 72.0,
                quality: 75,
                max_byte_ratio: 1.0,
                skip_pages: Vec::new(),
            },
            3,
        )
        .unwrap();
        assert!(!report.changed);
        assert_eq!(report.json["images"], serde_json::json!([]));
        assert_eq!(report.json["pages"], serde_json::json!([]));
    }

    #[test]
    fn cyclic_pin_graph_terminates_via_shared_visited_set_and_pins_image() {
        let mut document = Document::with_version("1.7");
        let pages = document.new_object_id();
        let image = add_jpeg_image(&mut document);
        let form_a = document.new_object_id();
        let pattern_b = document.new_object_id();
        document.set_object(
            form_a,
            Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                    "Resources" => dictionary! { "Pattern" => dictionary! { "P" => pattern_b } },
                },
                b"/Pattern cs /P scn 0 0 100 100 re f\n".to_vec(),
            ),
        );
        document.set_object(
            pattern_b,
            Stream::new(
                dictionary! {
                    "Type" => "Pattern",
                    "PatternType" => 1,
                    "PaintType" => 1,
                    "TilingType" => 1,
                    "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                    "XStep" => 100,
                    "YStep" => 100,
                    "Resources" => dictionary! {
                        "XObject" => dictionary! { "Back" => form_a, "Img" => image },
                    },
                },
                b"/Img Do\n".to_vec(),
            ),
        );
        let annot = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Stamp",
            "Rect" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "AP" => dictionary! { "N" => form_a },
        });
        let contents = document.add_object(Stream::new(
            dictionary! {},
            b"q 72 0 0 72 0 0 cm /Img Do Q\n".to_vec(),
        ));
        let page = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages,
            "MediaBox" => vec![0.into(), 0.into(), 400.into(), 400.into()],
            "Resources" => dictionary! { "XObject" => dictionary! { "Img" => image } },
            "Contents" => contents,
            "Annots" => vec![Object::Reference(annot)],
        });
        finalize_single_page(&mut document, page, pages);

        let bytes = save_document(document);
        let (source, incremental) = incremental_from_bytes(&bytes).unwrap();
        let mut walk = ImageWalk {
            incremental: &incremental,
            structural: Some(&source as StructuralSource),
            target_dpi: 72.0,
            max_pin_nodes: 32,
            uses: HashMap::new(),
            pinned: HashSet::new(),
            pin_visited: HashSet::new(),
            pin_nodes_visited: 0,
            pin_budget_exceeded: false,
        };
        walk.walk_page(1, page).unwrap();

        assert!(!walk.pin_budget_exceeded);
        assert!(walk.pinned.contains(&image));
    }

    #[test]
    fn walk_records_default_rgb_gray_cmyk_and_ignores_null_or_dangling_entries() {
        let mut document = Document::with_version("1.7");
        let pages = document.new_object_id();
        let img_page = add_jpeg_image(&mut document);
        let img_form = add_jpeg_image(&mut document);
        let img_absent = add_jpeg_image(&mut document);
        let cal_rgb = Object::Array(vec![
            Object::Name(b"CalRGB".to_vec()),
            Object::Dictionary(dictionary! {
                "WhitePoint" => vec![0.9505.into(), 1.into(), 1.089.into()],
            }),
        ]);
        let cal_gray = Object::Array(vec![
            Object::Name(b"CalGray".to_vec()),
            Object::Dictionary(dictionary! {
                "WhitePoint" => vec![0.9505.into(), 1.into(), 1.089.into()],
            }),
        ]);
        let form = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "FormImg" => img_form },
                    "ColorSpace" => dictionary! {
                        "DefaultGray" => cal_gray,
                        "DefaultCMYK" => Object::Name(b"DeviceCMYK".to_vec()),
                    },
                },
            },
            b"q 72 0 0 72 0 0 cm /FormImg Do Q\n".to_vec(),
        ));
        let null_form = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "AbsentImg" => img_absent },
                    "ColorSpace" => dictionary! {
                        "DefaultRGB" => Object::Null,
                        "DefaultGray" => Object::Reference((9999, 0)),
                    },
                },
            },
            b"q 72 0 0 72 0 0 cm /AbsentImg Do Q\n".to_vec(),
        ));
        let page1_cs = document.add_object(dictionary! { "DefaultRGB" => cal_rgb });
        let contents1 = document.add_object(Stream::new(
            dictionary! {},
            b"q 72 0 0 72 0 0 cm /PageImg Do Q /Fm Do\n".to_vec(),
        ));
        let page1 = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages,
            "MediaBox" => vec![0.into(), 0.into(), 400.into(), 400.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! { "PageImg" => img_page, "Fm" => form },
                "ColorSpace" => page1_cs,
            },
            "Contents" => contents1,
        });
        let contents2 = document.add_object(Stream::new(dictionary! {}, b"/NullFm Do\n".to_vec()));
        let page2 = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages,
            "MediaBox" => vec![0.into(), 0.into(), 400.into(), 400.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! { "NullFm" => null_form },
            },
            "Contents" => contents2,
        });
        document.set_object(
            pages,
            dictionary! {
                "Type" => "Pages",
                "Count" => 2,
                "Kids" => vec![Object::Reference(page1), Object::Reference(page2)],
            },
        );
        let catalog = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages,
        });
        document.trailer.set("Root", catalog);

        let bytes = save_document(document);
        let (source, incremental) = incremental_from_bytes(&bytes).unwrap();
        let mut walk = ImageWalk {
            incremental: &incremental,
            structural: Some(&source as StructuralSource),
            target_dpi: 72.0,
            max_pin_nodes: MAX_PIN_TRAVERSAL_NODES,
            uses: HashMap::new(),
            pinned: HashSet::new(),
            pin_visited: HashSet::new(),
            pin_nodes_visited: 0,
            pin_budget_exceeded: false,
        };
        walk.walk_page(1, page1).unwrap();
        walk.walk_page(2, page2).unwrap();

        let page_spaces = walk.uses[&img_page].default_spaces;
        assert!(page_spaces.has_rgb());
        assert!(!page_spaces.has_gray());
        assert!(!page_spaces.has_cmyk());

        let form_spaces = walk.uses[&img_form].default_spaces;
        assert!(form_spaces.has_rgb());
        assert!(form_spaces.has_gray());
        assert!(form_spaces.has_cmyk());

        let absent_spaces = walk.uses[&img_absent].default_spaces;
        assert!(!absent_spaces.has_rgb());
        assert!(!absent_spaces.has_gray());
        assert!(!absent_spaces.has_cmyk());
    }
}
