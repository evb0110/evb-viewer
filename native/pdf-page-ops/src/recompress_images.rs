//! Recompresses the images that pages draw, leaving everything else as it
//! is. Images are sized from their largest placement and retain their object
//! number and stream unless a new encoding saves enough bytes.
//!
//! Only images whose size is known from page content are touched. An image
//! that an annotation appearance, a pattern or a Type 3 glyph also draws
//! keeps its bytes, and so does one drawn by content that cannot be read.
//!
//! A lossy pass re-encodes admitted JPEGs and, when asked, the provably safe
//! subset of Flate or uncompressed 8-bit gray and RGB images as JPEG. A
//! lossless pass never resamples and never re-encodes lossily: it strips
//! JPEG metadata and re-encodes one-bit gray images as JBIG2 or CCITT G4.

use super::*;
use crate::lossless_images::{
    canonical_bilevel, decode_parms_of_single_filter, encode_smallest_bilevel, single_filter_name,
    strip_jpeg_metadata, BilevelCodec,
};
use crate::page_geometry::resolve_page_user_unit;
use crate::split_pages::PdfMatrix;
use serde::Serialize;
use std::cell::Cell;
use std::collections::BTreeSet;

const MAX_CONTENT_BYTES: usize = 64 * 1024 * 1024;
const MAX_IMAGE_STREAM_BYTES: usize = 256 * 1024 * 1024;
const MAX_FORM_DEPTH: usize = 32;
/// Maximum number of resource-graph nodes pinning traversals inspect across a
/// document before failing safe by leaving every candidate image untouched.
/// Each mark with its own appearance costs a few nodes, so this must stay far
/// above what a long, heavily annotated document holds.
pub(crate) const MAX_PIN_TRAVERSAL_NODES: usize = 1_000_000;
/// An image is shrunk only when it holds this much more resolution than the
/// target, so a near miss is not resampled for little gain.
const DOWNSAMPLE_ABOVE_TARGET: f64 = 1.2;
const DEFAULT_QUALITY: u8 = 82;
const MIN_TARGET_DPI: f64 = 36.0;

fn default_quality() -> u8 {
    DEFAULT_QUALITY
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum RecompressColorMode {
    #[default]
    Original,
    /// Color images are stored as one gray channel.
    Grayscale,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RecompressImagesFile {
    /// Resolution an image needs at the largest size it is drawn. Absent or
    /// null keeps every image's pixel dimensions.
    #[serde(default)]
    pub(crate) target_dpi: Option<f64>,
    #[serde(default = "default_quality")]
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
    #[serde(default)]
    pub(crate) color_mode: RecompressColorMode,
    /// Also convert unmasked 8-bit `DeviceRGB`/`DeviceGray` Flate or raw
    /// images to JPEG.
    #[serde(default)]
    pub(crate) recompress_flate_images: bool,
    /// Only rewrites that keep every pixel: JPEG metadata removal and
    /// one-bit JBIG2/CCITT re-encoding. Quality, color mode and target
    /// resolution are ignored.
    #[serde(default)]
    pub(crate) lossless_only: bool,
    /// Optional uniform pixel downscale factor in `[0.25, 1.0]`. Applied on top
    /// of `targetDpi` via `min(dpi_scale, image_scale)`, so scans with inflated
    /// 72-DPI page boxes can still be downscaled.
    #[serde(default)]
    pub(crate) image_scale: Option<f64>,
    /// Removes page `/Thumb` thumbnails.
    #[serde(default)]
    pub(crate) strip_thumbnails: bool,
    /// Removes PDF/A identification claims from catalog `/Metadata` XMP.
    #[serde(default)]
    pub(crate) strip_pdfa: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum ImageOutcome {
    Recompressed,
    NotSmaller,
    Unsupported,
}

/// How a recompressed image was rewritten.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum RewriteMethod {
    JpegRecompress,
    FlateToJpeg,
    JpegMetadataStrip,
    BilevelJbig2,
    BilevelCcittG4,
}

struct ImageResult {
    outcome: ImageOutcome,
    method: Option<RewriteMethod>,
    source_bytes: u64,
    new_bytes: u64,
}

impl ImageResult {
    fn unsupported(source_bytes: u64) -> Self {
        Self {
            outcome: ImageOutcome::Unsupported,
            method: None,
            source_bytes,
            new_bytes: 0,
        }
    }

    fn not_smaller(source_bytes: u64, new_bytes: u64) -> Self {
        Self {
            outcome: ImageOutcome::NotSmaller,
            method: None,
            source_bytes,
            new_bytes,
        }
    }

    fn recompressed(method: RewriteMethod, source_bytes: u64, new_bytes: u64) -> Self {
        Self {
            outcome: ImageOutcome::Recompressed,
            method: Some(method),
            source_bytes,
            new_bytes,
        }
    }
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RecompressSummary {
    pub(crate) jpeg_recompressed: u32,
    pub(crate) flate_converted: u32,
    pub(crate) lossless_jpeg_stripped: u32,
    pub(crate) lossless_bilevel_reencoded: u32,
    pub(crate) thumbnails_stripped: u32,
    not_smaller: u32,
    unsupported: u32,
}

impl RecompressSummary {
    fn count(&mut self, result: &ImageResult) {
        let counter = match (result.outcome, result.method) {
            (ImageOutcome::NotSmaller, _) => &mut self.not_smaller,
            (ImageOutcome::Unsupported, _) | (ImageOutcome::Recompressed, None) => {
                &mut self.unsupported
            }
            (ImageOutcome::Recompressed, Some(RewriteMethod::JpegRecompress)) => {
                &mut self.jpeg_recompressed
            }
            (ImageOutcome::Recompressed, Some(RewriteMethod::FlateToJpeg)) => {
                &mut self.flate_converted
            }
            (ImageOutcome::Recompressed, Some(RewriteMethod::JpegMetadataStrip)) => {
                &mut self.lossless_jpeg_stripped
            }
            (
                ImageOutcome::Recompressed,
                Some(RewriteMethod::BilevelJbig2 | RewriteMethod::BilevelCcittG4),
            ) => &mut self.lossless_bilevel_reencoded,
        };
        *counter += 1;
    }
}

fn validate_recompress_images(instructions: RecompressImagesFile) -> Result<RecompressImagesFile> {
    if !(instructions.max_byte_ratio > 0.0 && instructions.max_byte_ratio <= 1.0) {
        return Err("recompress-images maxByteRatio must be in (0, 1]".into());
    }
    if let Some(target_dpi) = instructions.target_dpi {
        if !(target_dpi.is_finite() && target_dpi >= MIN_TARGET_DPI) {
            return Err("recompress-images targetDpi must be at least 36".into());
        }
    }
    if let Some(image_scale) = instructions.image_scale {
        if !(image_scale.is_finite() && (0.25..=1.0).contains(&image_scale)) {
            return Err("recompress-images imageScale must be in [0.25, 1]".into());
        }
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
pub(crate) struct ImageUse {
    /// Largest fraction of the stored pixels any placement needs, per axis
    /// taken at the target resolution. At a target of one DPI this is the
    /// reciprocal of the image's lowest physical resolution on any axis.
    pub(crate) needed_scale: f64,
    pub(crate) pages: BTreeSet<u32>,
    /// Default color spaces active at any placement of this image.
    default_spaces: DefaultColorSpaces,
}

enum PinItem {
    Object(ObjectId),
    Dict(Dictionary),
}

pub(crate) struct ImageWalk<'a> {
    incremental: &'a IncrementalDocument,
    structural: Option<StructuralSource<'a>>,
    target_dpi: f64,
    max_pin_nodes: usize,
    pub(crate) uses: HashMap<ObjectId, ImageUse>,
    /// Images drawn somewhere this walk could not follow; they keep their bytes.
    pub(crate) pinned: HashSet<ObjectId>,
    /// Shared visited set across all pinning traversals in the document.
    pin_visited: HashSet<ObjectId>,
    /// Total nodes popped across all pinning traversals in the document.
    pin_nodes_visited: usize,
    /// Set when pinning traversals exceed `max_pin_nodes`; fail-safe leaves
    /// every candidate untouched so unwalked references cannot be degraded.
    pub(crate) pin_budget_exceeded: bool,
    /// Names each Type 3 glyph read so far draws, or `None` for one that cannot be read. Pages
    /// that share a font give those names their own XObjects.
    glyph_draws: HashMap<ObjectId, Option<Vec<Vec<u8>>>>,
    /// Decoded content bytes read so far, for callers that bound the walk.
    pub(crate) content_bytes_read: Cell<usize>,
}

impl<'a> ImageWalk<'a> {
    pub(crate) fn new(
        incremental: &'a IncrementalDocument,
        structural: Option<StructuralSource<'a>>,
        target_dpi: f64,
        max_pin_nodes: usize,
    ) -> Self {
        Self {
            incremental,
            structural,
            target_dpi,
            max_pin_nodes,
            uses: HashMap::new(),
            pinned: HashSet::new(),
            pin_visited: HashSet::new(),
            pin_nodes_visited: 0,
            pin_budget_exceeded: false,
            glyph_draws: HashMap::new(),
            content_bytes_read: Cell::new(0),
        }
    }

    /// Whether this walk leaves `id` free to rewrite: drawn only where the
    /// walk could follow, and no traversal ran out of budget.
    pub(crate) fn is_rewritable(&self, id: ObjectId) -> bool {
        !self.pin_budget_exceeded && !self.pinned.contains(&id) && self.uses.contains_key(&id)
    }
}

impl ImageWalk<'_> {
    fn document(&self) -> &Document {
        &self.incremental.previous_document
    }

    fn decoded_stream(&self, id: ObjectId, limit: usize) -> Option<Vec<u8>> {
        let bytes = self
            .incremental
            .read_base_stream_bounded(self.structural, id, limit)
            .ok()
            .flatten()?;
        self.content_bytes_read
            .set(self.content_bytes_read.get().saturating_add(bytes.len()));
        Some(bytes)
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
                Object::Reference(_) => {
                    if let Ok((Some(id), Object::Dictionary(_))) =
                        self.document().dereference(smask)
                    {
                        pending.push(PinItem::Object(id));
                    } else if dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Image")
                    {
                        if let Ok(id) = smask.as_reference() {
                            pending.push(PinItem::Object(id));
                        }
                    }
                }
                _ => {}
            }
        }
        if dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Image") {
            if let Ok(Object::Reference(id)) = dict.get(b"Mask") {
                pending.push(PinItem::Object(*id));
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
        &mut self,
        stream_id: ObjectId,
        parent_xobjects: Option<&Dictionary>,
        pending: &mut Vec<PinItem>,
    ) {
        let Some(xobjects) = parent_xobjects else {
            return;
        };
        let names = match self.glyph_draws.remove(&stream_id) {
            Some(names) => names,
            None => self.drawn_names(stream_id),
        };
        match &names {
            Some(names) => {
                for entry in names.iter().filter_map(|name| xobjects.get(name).ok()) {
                    Self::enqueue_object_or_dict(entry, pending);
                }
            }
            None => {
                for (_, entry) in xobjects.iter() {
                    Self::enqueue_object_or_dict(entry, pending);
                }
            }
        }
        self.glyph_draws.insert(stream_id, names);
    }

    /// The names the `Do` operators of a stream draw, or `None` when it cannot be read.
    fn drawn_names(&self, stream_id: ObjectId) -> Option<Vec<Vec<u8>>> {
        let bytes = self.decoded_stream(stream_id, MAX_CONTENT_BYTES)?;
        let content = parse_content(&bytes).ok()?.ok()?;
        Some(
            content
                .operations
                .iter()
                .filter(|operation| operation.operator == "Do")
                .filter_map(|operation| operation.operands.first()?.as_name().ok())
                .map(<[u8]>::to_vec)
                .collect(),
        )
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

    pub(crate) fn walk_page(&mut self, page_number: u32, page_id: ObjectId) -> Result<()> {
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
            // A stream referenced as another image's /SMask or /Mask carries
            // opacity or stencil data and must never be lossily re-encoded.
            let mask_refs = [
                stream
                    .dict
                    .get(b"SMask")
                    .ok()
                    .and_then(|obj| obj.as_reference().ok()),
                stream
                    .dict
                    .get(b"Mask")
                    .ok()
                    .and_then(|obj| obj.as_reference().ok()),
            ];
            let size = |key: &[u8]| {
                stream
                    .dict
                    .get(key)
                    .and_then(Object::as_i64)
                    .ok()
                    .filter(|value| *value > 0)
            };
            let dimensions = (size(b"Width"), size(b"Height"));
            for mask_id in mask_refs.into_iter().flatten() {
                self.pinned.insert(mask_id);
            }
            let (Some(width), Some(height)) = dimensions else {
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

/// The stored bytes of base image `id`, read from the source when the base
/// load left them unread, or `None` when they cannot be read back.
fn stored_image_bytes(
    incremental: &IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
    id: ObjectId,
) -> Result<Option<Vec<u8>>> {
    let stream = incremental.previous_document.get_object(id)?.as_stream()?;
    if !incremental.unavailable_base_streams.contains(&id) {
        return Ok(Some(stream.content.clone()));
    }
    let Some(source) = structural else {
        return Ok(None);
    };
    // An image the source cannot give back keeps its bytes.
    Ok(source.raw_stream(id, MAX_IMAGE_STREAM_BYTES).ok())
}

fn resolved_value(document: &Document, dict: &Dictionary, key: &[u8]) -> Option<Object> {
    dict.get(key)
        .ok()
        .and_then(|value| document.dereference(value).ok())
        .map(|(_, value)| value.clone())
}

/// What a JPEG's dictionary says about how it decodes.
struct JpegAdmission {
    /// Its color space reads one component.
    gray_space: bool,
    icc_space: bool,
}

/// Whether a JPEG can be rewritten without changing how it is decoded:
/// 8-bit gray or RGB, no decode parameters, no decode array, and no mask
/// whose samples must line up with its own.
fn jpeg_admission(document: &Document, dict: &Dictionary) -> Option<JpegAdmission> {
    let resolved = |key: &[u8]| resolved_value(document, dict, key);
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
    supported.then_some(JpegAdmission {
        gray_space: components == Some(1),
        icc_space,
    })
}

/// The layout of a Flate or uncompressed 8-bit image this pass can decode
/// exactly and store as JPEG without changing how it reads: `DeviceRGB` or
/// `DeviceGray` named directly, no mask of any kind, no decode array, and at
/// most a PNG predictor whose rows match the image's own.
fn flate_admission(document: &Document, dict: &Dictionary) -> Option<u8> {
    let resolved = |key: &[u8]| resolved_value(document, dict, key);
    let components = match resolved(b"ColorSpace")? {
        Object::Name(name) if name == b"DeviceRGB" => 3u8,
        Object::Name(name) if name == b"DeviceGray" => 1,
        _ => return None,
    };
    if resolved(b"BitsPerComponent").and_then(|bits| bits.as_i64().ok()) != Some(8)
        || [
            b"Mask".as_slice(),
            b"SMask",
            b"SMaskInData",
            b"Matte",
            b"ImageMask",
            b"Decode",
        ]
        .iter()
        .any(|key| dict.has(key))
    {
        return None;
    }
    let width = resolved(b"Width").and_then(|width| width.as_i64().ok())?;
    let parms = decode_parms_of_single_filter(document, dict)?;
    match single_filter_name(document, dict)?.as_deref() {
        None if parms.is_none() => {}
        Some(b"FlateDecode") => {
            if let Some(parms) = &parms {
                let value = |key: &[u8], default: i64| {
                    crate::lossless_images::dict_int(document, parms, key).unwrap_or(default)
                };
                let predictor = value(b"Predictor", 1);
                let rows_match = value(b"Columns", 1) == width
                    && value(b"Colors", 1) == i64::from(components)
                    && value(b"BitsPerComponent", 8) == 8;
                if predictor != 1 && !((10..=15).contains(&predictor) && rows_match) {
                    return None;
                }
            }
        }
        _ => return None,
    }
    Some(components)
}

/// Whether `recompress-images` admits image `dict` for a lossy rewrite: a
/// JPEG it can re-encode, or a Flate or uncompressed image it can convert.
pub(crate) fn recompress_admits_image(document: &Document, dict: &Dictionary) -> bool {
    jpeg_admission(document, dict).is_some() || flate_admission(document, dict).is_some()
}

/// The browser's `recompressImages`: the revision `write_recompress_images_path`
/// appends, empty when no image got smaller, and the report it prints.
#[cfg(test)]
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
    #[cfg(any(not(target_family = "wasm"), feature = "optimization"))]
    pub(crate) changed_pages: Vec<u32>,
    #[cfg(any(not(target_family = "wasm"), feature = "optimization"))]
    pub(crate) summary: RecompressSummary,
    /// True when a lossy pass left at least one candidate image un-recompressed
    /// (so a follow-up lossless pass may still strip JPEG metadata or re-encode
    /// 1-bit images). Freshly re-encoded JPEGs never carry EXIF/XMP/COM metadata.
    #[cfg(any(not(target_family = "wasm"), feature = "optimization"))]
    pub(crate) has_remaining_lossless_candidates: bool,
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
        // This standalone operation has no host grant. Keep the ambient pool.
        usize::MAX,
        || Ok(()),
    )
}

pub(crate) fn recompress_images_with_pin_budget(
    incremental: &mut IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
    instructions: &RecompressImagesFile,
    max_pin_nodes: usize,
    workers: usize,
    check_cancel: impl Fn() -> Result<()>,
) -> Result<PassReport> {
    assert_plaintext_base(
        incremental.get_prev_documents(),
        "Encrypted PDFs are not supported by native page ops",
    )?;
    let resolver = PageTreeResolver::new(&incremental.previous_document)?;
    let skipped: HashSet<u32> = instructions.skip_pages.iter().copied().collect();
    let mut walk = ImageWalk::new(
        &*incremental,
        structural,
        instructions.target_dpi.unwrap_or(MIN_TARGET_DPI),
        max_pin_nodes,
    );
    // Walk every page (including skipPages) so shared images keep the largest
    // needed_scale, default color space constraints, and annotation/resource
    // pins from skipped pages. Candidate eligibility is filtered below.
    for page_number in 1..=resolver.page_count() {
        check_cancel()?;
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
    let mut summary = RecompressSummary::default();
    let mut installed_jbig2 = false;
    #[cfg(any(not(target_family = "wasm"), feature = "optimization"))]
    let mut has_remaining_lossless_candidates = false;

    let mut commit_outcome = |incremental: &mut IncrementalDocument,
                              id: ObjectId,
                              usage: &ImageUse,
                              result: ImageResult,
                              replacement: Option<(Dictionary, Vec<u8>)>|
     -> Result<()> {
        if let Some((dict, data)) = replacement {
            replace_image_stream(incremental, id, dict, data);
        }
        if result.outcome == ImageOutcome::Recompressed {
            pages.extend(usage.pages.iter().copied());
            installed_jbig2 |= result.method == Some(RewriteMethod::BilevelJbig2);
        } else {
            #[cfg(any(not(target_family = "wasm"), feature = "optimization"))]
            {
                has_remaining_lossless_candidates = true;
            }
        }
        summary.count(&result);
        let mut report = serde_json::json!({
            "objectNumber": id.0, "outcome": result.outcome,
            "sourceBytes": result.source_bytes, "recompressedBytes": result.new_bytes,
        });
        if let Some(method) = result.method {
            report["method"] = serde_json::to_value(method)?;
        }
        reports.push(report);
        Ok(())
    };

    #[cfg(not(target_family = "wasm"))]
    let (workers, pool) = if uses.len() > 1 && workers > 1 && workers < rayon::current_num_threads()
    {
        // Both image work and its encoder pair share this pool. If the host
        // cannot start its threads, the existing serial path needs no new ones.
        match rayon::ThreadPoolBuilder::new().num_threads(workers).build() {
            Ok(pool) => (workers, Some(pool)),
            Err(_) => (1, None),
        }
    } else {
        (workers, None)
    };

    #[cfg(not(target_family = "wasm"))]
    if uses.len() > 1 && workers > 1 {
        use rayon::prelude::*;

        const RECOMPRESS_BATCH_BYTES: usize = 32 * 1024 * 1024;
        let max_batch_items = (workers.min(rayon::current_num_threads()) * 2).max(8);
        let mut iter = uses.into_iter().peekable();
        while iter.peek().is_some() {
            check_cancel()?;
            let mut batch = Vec::with_capacity(max_batch_items);
            let mut batch_bytes = 0usize;
            for (id, usage) in iter.by_ref() {
                check_cancel()?;
                let job = if instructions.lossless_only {
                    prepare_lossless_image_job(incremental, structural, id)?
                } else {
                    prepare_lossy_image_job(incremental, structural, id, instructions)?
                };
                batch_bytes = batch_bytes.saturating_add(job.raw_bytes_len());
                batch.push((id, usage, job));
                if batch.len() >= max_batch_items || batch_bytes >= RECOMPRESS_BATCH_BYTES {
                    break;
                }
            }
            let doc = &incremental.previous_document;
            let compress = || {
                let image = |(id, usage, job): (_, ImageUse, _)| {
                    let (result, replacement) =
                        execute_image_job(doc, job, &usage, instructions, true);
                    (id, usage, result, replacement)
                };
                if batch.len() == 1 {
                    batch.into_iter().map(image).collect::<Vec<_>>()
                } else {
                    batch.into_par_iter().map(image).collect()
                }
            };
            let outcomes = match &pool {
                Some(pool) => pool.install(compress),
                None => compress(),
            };
            for (id, usage, result, replacement) in outcomes {
                commit_outcome(incremental, id, &usage, result, replacement)?;
            }
        }
    } else {
        for (id, usage) in uses {
            check_cancel()?;
            let job = if instructions.lossless_only {
                prepare_lossless_image_job(incremental, structural, id)?
            } else {
                prepare_lossy_image_job(incremental, structural, id, instructions)?
            };
            let (result, replacement) = execute_image_job(
                &incremental.previous_document,
                job,
                &usage,
                instructions,
                workers > 1,
            );
            commit_outcome(incremental, id, &usage, result, replacement)?;
        }
    }

    #[cfg(target_family = "wasm")]
    for (id, usage) in uses {
        check_cancel()?;
        let job = if instructions.lossless_only {
            prepare_lossless_image_job(incremental, structural, id)?
        } else {
            prepare_lossy_image_job(incremental, structural, id, instructions)?
        };
        let (result, replacement) = execute_image_job(
            &incremental.previous_document,
            job,
            &usage,
            instructions,
            workers > 1,
        );
        commit_outcome(incremental, id, &usage, result, replacement)?;
    }
    if instructions.strip_thumbnails {
        for page_number in 1..=resolver.page_count() {
            check_cancel()?;
            let page_id = resolver.page_id(&incremental.previous_document, page_number)?;
            if !incremental
                .previous_document
                .get_dictionary(page_id)?
                .has(b"Thumb")
            {
                continue;
            }
            incremental.opt_clone_object_to_new_document(page_id)?;
            incremental
                .new_document
                .get_dictionary_mut(page_id)?
                .remove(b"Thumb");
            summary.thumbnails_stripped += 1;
        }
    }

    let pdfa_stripped = if instructions.strip_pdfa {
        crate::conformance::strip_catalog_pdfa_metadata(incremental, structural)?
    } else {
        false
    };

    let changed = !pages.is_empty() || summary.thumbnails_stripped > 0 || pdfa_stripped;
    if changed {
        let prev_version = incremental.get_prev_documents().version.clone();
        // /JBIG2Decode requires PDF 1.4+ (ISO 32000-1 §7.4.7). Raise the
        // effective version via Catalog /Version when an incremental update
        // installs JBIG2 into a pre-1.4 base document.
        let needs_v14 = installed_jbig2 && is_pdf_version_below_1_4(&prev_version);
        if needs_v14 {
            incremental.new_document.version = "1.4".to_string();
            if let Ok(catalog_id) = incremental
                .previous_document
                .trailer
                .get(b"Root")
                .and_then(Object::as_reference)
            {
                let catalog_version_below_1_4 = incremental
                    .previous_document
                    .get_dictionary(catalog_id)
                    .ok()
                    .and_then(|dict| dict.get(b"Version").ok())
                    .and_then(|obj| obj.as_name().ok())
                    .and_then(|name| std::str::from_utf8(name).ok())
                    .is_none_or(is_pdf_version_below_1_4);
                if catalog_version_below_1_4 {
                    incremental.opt_clone_object_to_new_document(catalog_id)?;
                    incremental
                        .new_document
                        .get_dictionary_mut(catalog_id)?
                        .set("Version", Object::Name(b"1.4".to_vec()));
                }
            }
        } else {
            incremental.new_document.version = prev_version;
        }
    }
    Ok(PassReport {
        json: serde_json::json!({
            "format": "evb-pdf-recompress-images",
            "images": reports,
            "pages": pages,
            "summary": summary,
        }),
        changed,
        #[cfg(any(not(target_family = "wasm"), feature = "optimization"))]
        changed_pages: pages.into_iter().collect(),
        #[cfg(any(not(target_family = "wasm"), feature = "optimization"))]
        summary,
        #[cfg(any(not(target_family = "wasm"), feature = "optimization"))]
        has_remaining_lossless_candidates,
    })
}

/// Whether a PDF version string like `"1.3"` is strictly lower than 1.4.
fn is_pdf_version_below_1_4(version: &str) -> bool {
    let mut parts = version.trim().split('.');
    let Some(major) = parts.next().and_then(|part| part.parse::<u32>().ok()) else {
        return false;
    };
    let Some(minor) = parts.next().and_then(|part| part.parse::<u32>().ok()) else {
        return false;
    };
    (major, minor) < (1, 4)
}

/// Whether a new encoding of `new_len` bytes is kept over `source_len`.
fn accepted(new_len: usize, source_len: usize, instructions: &RecompressImagesFile) -> bool {
    let within_ratio = new_len as f64 <= source_len as f64 * instructions.max_byte_ratio;
    within_ratio && (!instructions.lossless_only || new_len < source_len)
}

fn replace_image_stream(
    incremental: &mut IncrementalDocument,
    id: ObjectId,
    dict: Dictionary,
    data: Vec<u8>,
) {
    let mut replacement = Stream::new(dict, data);
    replacement.allows_compression = false;
    incremental
        .new_document
        .set_object(id, Object::Stream(replacement));
}

enum PreparedImageJob {
    UnsupportedZero,
    Lossless {
        dict: Dictionary,
        is_dct: bool,
        bytes: Vec<u8>,
    },
    LossyJpeg {
        dict: Dictionary,
        admission: JpegAdmission,
        bytes: Vec<u8>,
    },
    LossyFlate {
        dict: Dictionary,
        components: u8,
        bytes: Vec<u8>,
    },
}

impl PreparedImageJob {
    #[cfg(not(target_family = "wasm"))]
    fn raw_bytes_len(&self) -> usize {
        match self {
            Self::UnsupportedZero => 0,
            Self::Lossless { bytes, .. }
            | Self::LossyJpeg { bytes, .. }
            | Self::LossyFlate { bytes, .. } => bytes.len(),
        }
    }
}

fn prepare_lossless_image_job(
    incremental: &IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
    id: ObjectId,
) -> Result<PreparedImageJob> {
    let document = &incremental.previous_document;
    let dict = document.get_object(id)?.as_stream()?.dict.clone();
    let is_dct = single_filter_name(document, &dict)
        .flatten()
        .is_some_and(|filter| filter == b"DCTDecode");
    let Some(bytes) = stored_image_bytes(incremental, structural, id)? else {
        return Ok(PreparedImageJob::UnsupportedZero);
    };
    Ok(PreparedImageJob::Lossless {
        dict,
        is_dct,
        bytes,
    })
}

fn prepare_lossy_image_job(
    incremental: &IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
    id: ObjectId,
    instructions: &RecompressImagesFile,
) -> Result<PreparedImageJob> {
    let document = &incremental.previous_document;
    let dict = document.get_object(id)?.as_stream()?.dict.clone();
    if let Some(admission) = jpeg_admission(document, &dict) {
        let Some(bytes) = stored_image_bytes(incremental, structural, id)? else {
            return Ok(PreparedImageJob::UnsupportedZero);
        };
        return Ok(PreparedImageJob::LossyJpeg {
            dict,
            admission,
            bytes,
        });
    }
    let Some(components) = instructions
        .recompress_flate_images
        .then(|| flate_admission(document, &dict))
        .flatten()
    else {
        return Ok(PreparedImageJob::UnsupportedZero);
    };
    let Some(bytes) = stored_image_bytes(incremental, structural, id)? else {
        return Ok(PreparedImageJob::UnsupportedZero);
    };
    Ok(PreparedImageJob::LossyFlate {
        dict,
        components,
        bytes,
    })
}

fn execute_image_job(
    document: &Document,
    job: PreparedImageJob,
    usage: &ImageUse,
    instructions: &RecompressImagesFile,
    parallel_codecs: bool,
) -> (ImageResult, Option<(Dictionary, Vec<u8>)>) {
    match job {
        PreparedImageJob::UnsupportedZero => (ImageResult::unsupported(0), None),
        PreparedImageJob::Lossless {
            dict,
            is_dct,
            bytes,
        } => {
            execute_lossless_image_job(document, dict, is_dct, bytes, instructions, parallel_codecs)
        }
        PreparedImageJob::LossyJpeg {
            dict,
            admission,
            bytes,
        } => execute_lossy_jpeg_job(dict, admission, bytes, usage, instructions),
        PreparedImageJob::LossyFlate {
            dict,
            components,
            bytes,
        } => execute_lossy_flate_job(document, dict, components, bytes, usage, instructions),
    }
}

/// The lossless pass: strips JPEG metadata, or re-encodes an ordinary one-bit
/// gray image as JBIG2 or CCITT Group 4, keeping every pixel.
fn execute_lossless_image_job(
    document: &Document,
    mut dict: Dictionary,
    is_dct: bool,
    bytes: Vec<u8>,
    instructions: &RecompressImagesFile,
    parallel_codecs: bool,
) -> (ImageResult, Option<(Dictionary, Vec<u8>)>) {
    let source_bytes = bytes.len() as u64;
    if is_dct {
        let Some(stripped) = strip_jpeg_metadata(&bytes) else {
            return (ImageResult::not_smaller(source_bytes, source_bytes), None);
        };
        let new_bytes = stripped.len() as u64;
        if !accepted(stripped.len(), bytes.len(), instructions) {
            return (ImageResult::not_smaller(source_bytes, new_bytes), None);
        }
        return (
            ImageResult::recompressed(RewriteMethod::JpegMetadataStrip, source_bytes, new_bytes),
            Some((dict, stripped)),
        );
    }
    let Some(canonical) = canonical_bilevel(document, &dict, &bytes) else {
        return (ImageResult::unsupported(source_bytes), None);
    };
    let Some((codec, data, entries)) = encode_smallest_bilevel(&canonical, parallel_codecs) else {
        return (ImageResult::unsupported(source_bytes), None);
    };
    let new_bytes = data.len() as u64;
    if !accepted(data.len(), bytes.len(), instructions) {
        return (ImageResult::not_smaller(source_bytes, new_bytes), None);
    }
    for key in [b"Filter".as_slice(), b"DecodeParms", b"Decode", b"DL"] {
        dict.remove(key);
    }
    for (key, value) in entries {
        dict.set(key, value);
    }
    (
        ImageResult::recompressed(
            match codec {
                BilevelCodec::Jbig2 => RewriteMethod::BilevelJbig2,
                BilevelCodec::CcittG4 => RewriteMethod::BilevelCcittG4,
            },
            source_bytes,
            new_bytes,
        ),
        Some((dict, data)),
    )
}

/// The fraction of its stored pixels an image keeps on each axis.
fn resample_scale(usage: &ImageUse, instructions: &RecompressImagesFile) -> f64 {
    let dpi_scale = if instructions.target_dpi.is_some()
        && usage.needed_scale * DOWNSAMPLE_ABOVE_TARGET < 1.0
    {
        usage.needed_scale
    } else {
        1.0
    };
    let user_scale = instructions.image_scale.unwrap_or(1.0);
    dpi_scale.min(user_scale)
}

fn stored_dimensions(dict: &Dictionary) -> Option<(u32, u32)> {
    let stored = |key: &[u8]| {
        let value = dict.get(key).and_then(Object::as_i64).ok()?;
        u32::try_from(value).ok().filter(|value| *value > 0)
    };
    Some((stored(b"Width")?, stored(b"Height")?))
}

fn execute_lossy_jpeg_job(
    mut dict: Dictionary,
    admission: JpegAdmission,
    bytes: Vec<u8>,
    usage: &ImageUse,
    instructions: &RecompressImagesFile,
) -> (ImageResult, Option<(Dictionary, Vec<u8>)>) {
    let source_bytes = bytes.len() as u64;
    let Some((width, height)) = stored_dimensions(&dict) else {
        return (ImageResult::unsupported(source_bytes), None);
    };
    let scale = resample_scale(usage, instructions);
    let target = |size: u32| ((size as f64 * scale).ceil() as u32).clamp(1, size);
    let to_gray = instructions.color_mode == RecompressColorMode::Grayscale
        && !usage.default_spaces.has_gray();
    let defaults_pin_color = usage.default_spaces.has_rgb() || usage.default_spaces.has_gray();
    let convert = to_gray && !admission.gray_space;
    let recompressed = evb_image_codecs::jpeg::recompress_jpeg_with_options(
        &bytes,
        target(width),
        target(height),
        instructions.quality,
        evb_image_codecs::DEFAULT_MAX_IMAGE_PIXELS,
        convert,
    );
    let keep_three_components =
        !admission.gray_space && !convert && (admission.icc_space || defaults_pin_color);
    let Some(recompressed) = recompressed.ok().filter(|jpeg| {
        (!admission.gray_space || jpeg.grayscale) && (!keep_three_components || !jpeg.grayscale)
    }) else {
        return (ImageResult::unsupported(source_bytes), None);
    };
    let new_bytes = recompressed.data.len() as u64;
    if !accepted(recompressed.data.len(), bytes.len(), instructions) {
        return (ImageResult::not_smaller(source_bytes, new_bytes), None);
    }
    dict.set("Width", i64::from(recompressed.width));
    dict.set("Height", i64::from(recompressed.height));
    if recompressed.grayscale && !admission.gray_space {
        dict.set("ColorSpace", Object::Name(b"DeviceGray".to_vec()));
    }
    (
        ImageResult::recompressed(RewriteMethod::JpegRecompress, source_bytes, new_bytes),
        Some((dict, recompressed.data)),
    )
}

fn execute_lossy_flate_job(
    document: &Document,
    mut dict: Dictionary,
    components: u8,
    bytes: Vec<u8>,
    usage: &ImageUse,
    instructions: &RecompressImagesFile,
) -> (ImageResult, Option<(Dictionary, Vec<u8>)>) {
    let source_bytes = bytes.len() as u64;
    let Some((width, height)) = stored_dimensions(&dict) else {
        return (ImageResult::unsupported(source_bytes), None);
    };
    let Some(samples) = decode_flate_samples(document, &dict, &bytes, width, height, components)
    else {
        return (ImageResult::unsupported(source_bytes), None);
    };
    let scale = resample_scale(usage, instructions);
    let target = |size: u32| ((size as f64 * scale).ceil() as u32).clamp(1, size);
    let (next_width, next_height) = (target(width), target(height));
    let resized = if (next_width, next_height) == (width, height) {
        samples
    } else {
        match evb_image_codecs::jpeg::resize_pixels(
            &samples,
            width,
            height,
            components,
            next_width,
            next_height,
            evb_image_codecs::DEFAULT_MAX_IMAGE_PIXELS,
        ) {
            Ok(resized) => resized,
            Err(_) => return (ImageResult::unsupported(source_bytes), None),
        }
    };
    let to_gray = instructions.color_mode == RecompressColorMode::Grayscale
        && !usage.default_spaces.has_gray();
    let defaults_pin_color = usage.default_spaces.has_rgb() || usage.default_spaces.has_gray();
    let convert = to_gray && components == 3;
    let (pixels, channels) = if convert {
        (evb_image_codecs::jpeg::rgb_to_luma(&resized), 1)
    } else {
        (resized, components)
    };
    let Ok((data, color_space)) = evb_image_codecs::jpeg::encode_pixels_as_jpeg(
        &pixels,
        next_width,
        next_height,
        channels,
        instructions.quality,
    ) else {
        return (ImageResult::unsupported(source_bytes), None);
    };
    // A neutral RGB image the encoder stored as gray keeps its color space
    // only where no default color space remaps either one.
    let became_gray = components == 3 && color_space == "DeviceGray";
    if became_gray && !convert && defaults_pin_color {
        return (ImageResult::unsupported(source_bytes), None);
    }
    let new_bytes = data.len() as u64;
    if !accepted(data.len(), bytes.len(), instructions) {
        return (ImageResult::not_smaller(source_bytes, new_bytes), None);
    }
    for key in [b"DecodeParms".as_slice(), b"DL"] {
        dict.remove(key);
    }
    dict.set("Filter", Object::Name(b"DCTDecode".to_vec()));
    dict.set("Width", i64::from(next_width));
    dict.set("Height", i64::from(next_height));
    dict.set("ColorSpace", Object::Name(color_space.as_bytes().to_vec()));
    (
        ImageResult::recompressed(RewriteMethod::FlateToJpeg, source_bytes, new_bytes),
        Some((dict, data)),
    )
}

/// The interleaved 8-bit samples of an admitted Flate or uncompressed image,
/// or `None` unless they decode to exactly `width * height * components`.
fn decode_flate_samples(
    document: &Document,
    dict: &Dictionary,
    encoded: &[u8],
    width: u32,
    height: u32,
    components: u8,
) -> Option<Vec<u8>> {
    evb_image_codecs::assert_pixel_limit(width, height, evb_image_codecs::DEFAULT_MAX_IMAGE_PIXELS)
        .ok()?;
    let expected = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(usize::from(components))?;
    let samples = if single_filter_name(document, dict)?.is_none() {
        encoded.to_vec()
    } else {
        let stage = Stream::new(dict.clone(), encoded.to_vec());
        // PNG predictors prepend one filter-type byte per scanline before unprediction.
        let inflate_limit = expected.checked_add(height as usize)?;
        decompressed_stream_with_limit_in_document(document, &stage, inflate_limit).ok()?
    };
    (samples.len() == expected).then_some(samples)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::dictionary;

    fn instructions(json: &str) -> RecompressImagesFile {
        validate_recompress_images(
            parse_json_sidecar_bytes(json.as_bytes(), "recompress-images instructions").unwrap(),
        )
        .unwrap()
    }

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
        let mut walk = ImageWalk::new(&incremental, Some(&source as StructuralSource), 72.0, 3);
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
            &instructions(r#"{"targetDpi": 72, "quality": 75, "maxByteRatio": 1}"#),
            3,
            1,
            || Ok(()),
        )
        .unwrap();
        assert!(!report.changed);
        assert_eq!(report.json["images"], serde_json::json!([]));
        assert_eq!(report.json["pages"], serde_json::json!([]));
    }

    #[test]
    fn thousands_of_marks_do_not_stop_the_images_from_shrinking() {
        let mut document = Document::with_version("1.7");
        let pages = document.new_object_id();
        let jpeg = encode_rgb_jpeg(&photo_rgb(300, 300), 300, 300, 95);
        let image = document.add_object(jpeg_stream(jpeg, 300, 300));
        let mut annotations = Vec::new();
        for _ in 0..3_000 {
            let state = document.add_object(dictionary! { "Type" => "ExtGState", "CA" => 1 });
            let appearance = document.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 10.into(), 10.into()],
                    "Resources" => dictionary! { "ExtGState" => dictionary! { "G" => state } },
                },
                b"/G gs 0 0 10 10 re f\n".to_vec(),
            ));
            let annotation = document.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Highlight",
                "Rect" => vec![0.into(), 0.into(), 10.into(), 10.into()],
                "AP" => dictionary! { "N" => appearance },
            });
            annotations.push(Object::Reference(annotation));
        }
        let contents = document.add_object(Stream::new(
            dictionary! {},
            b"q 72 0 0 72 0 0 cm /Photo Do Q\n".to_vec(),
        ));
        let page = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages,
            "MediaBox" => vec![0.into(), 0.into(), 400.into(), 400.into()],
            "Resources" => dictionary! { "XObject" => dictionary! { "Photo" => image } },
            "Contents" => contents,
            "Annots" => annotations,
        });
        finalize_single_page(&mut document, page, pages);

        let (report, incremental) = run_pass(
            &save_document(document),
            r#"{"targetDpi": 150, "quality": 50, "maxByteRatio": 0.95}"#,
        );
        assert!(report.changed, "{}", report.json);
        let stream = rewritten(&incremental, image);
        assert_eq!(stream.dict.get(b"Width").unwrap().as_i64().unwrap(), 150);
    }

    #[test]
    fn a_shared_type3_glyph_is_read_once_and_pins_the_picture_of_every_page() {
        const GLYPH: &[u8] = b"500 0 d0 q 500 0 0 500 0 0 cm /Img Do Q\n";
        const CONTENT: &[u8] = b"q 72 0 0 72 0 0 cm /Other Do Q\n";
        for readable in [true, false] {
            let mut document = Document::with_version("1.7");
            let pages = document.new_object_id();
            let mut glyph = Stream::new(dictionary! {}, GLYPH.to_vec());
            if !readable {
                glyph.dict.set("Filter", "Unknown");
            }
            let glyph = document.add_object(glyph);
            let font = document.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "Type3",
                "CharProcs" => dictionary! { "a" => glyph },
            });
            let contents = document.add_object(Stream::new(dictionary! {}, CONTENT.to_vec()));
            let drawn = [(); 3].map(|()| {
                let images = [(); 2].map(|()| add_jpeg_image(&mut document));
                let page = document.add_object(dictionary! {
                    "Type" => "Page",
                    "Parent" => pages,
                    "MediaBox" => vec![0.into(), 0.into(), 400.into(), 400.into()],
                    "Resources" => dictionary! {
                        "Font" => dictionary! { "F" => font },
                        "XObject" => dictionary! { "Img" => images[0], "Other" => images[1] },
                    },
                    "Contents" => contents,
                });
                (page, images)
            });
            document.set_object(
                pages,
                dictionary! {
                    "Type" => "Pages",
                    "Count" => 3,
                    "Kids" => drawn.map(|(page, _)| Object::Reference(page)).to_vec(),
                },
            );
            let catalog = document.add_object(dictionary! {
                "Type" => "Catalog",
                "Pages" => pages,
            });
            document.trailer.set("Root", catalog);

            let bytes = save_document(document);
            let (source, incremental) = incremental_from_bytes(&bytes).unwrap();
            let mut walk = ImageWalk::new(
                &incremental,
                Some(&source as StructuralSource),
                72.0,
                MAX_PIN_TRAVERSAL_NODES,
            );
            for (number, (page, [named, other])) in (1..).zip(drawn) {
                walk.walk_page(number, page).unwrap();
                assert!(walk.pinned.contains(&named), "page {number}");
                // What a glyph that cannot be read draws is unknown, so it pins every picture.
                assert_eq!(walk.pinned.contains(&other), !readable, "page {number}");
            }
            if readable {
                assert_eq!(
                    walk.content_bytes_read.get(),
                    GLYPH.len() + 3 * CONTENT.len()
                );
            }
        }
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
        let mut walk = ImageWalk::new(&incremental, Some(&source as StructuralSource), 72.0, 32);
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
        let mut walk = ImageWalk::new(
            &incremental,
            Some(&source as StructuralSource),
            72.0,
            MAX_PIN_TRAVERSAL_NODES,
        );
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

    /// Smooth gradients with per-pixel noise, which JPEG codes far better
    /// than Flate.
    fn photo_rgb(width: u32, height: u32) -> Vec<u8> {
        let mut state = 0x1234_5678u32;
        let mut pixels = Vec::with_capacity((width * height * 3) as usize);
        for y in 0..height {
            for x in 0..width {
                for channel in 0..3u32 {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let base = (x * 2 + y * (channel + 1)) % 200;
                    pixels.push((base + (state >> 28)) as u8);
                }
            }
        }
        pixels
    }

    /// Four flat color blocks with sharp edges, as a screenshot holds.
    fn screenshot_rgb(width: u32, height: u32) -> Vec<u8> {
        let mut pixels = Vec::with_capacity((width * height * 3) as usize);
        for y in 0..height {
            for x in 0..width {
                let color: [u8; 3] = match (x < width / 2, y < height / 2) {
                    (true, true) => [255, 255, 255],
                    (false, true) => [30, 90, 200],
                    (true, false) => [0, 0, 0],
                    (false, false) => [240, 200, 20],
                };
                pixels.extend_from_slice(&color);
            }
        }
        pixels
    }

    fn encode_rgb_jpeg(pixels: &[u8], width: u16, height: u16, quality: u8) -> Vec<u8> {
        let mut bytes = Vec::new();
        jpeg_encoder::Encoder::new(&mut bytes, quality)
            .encode(pixels, width, height, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        bytes
    }

    fn jpeg_stream(data: Vec<u8>, width: u32, height: u32) -> Stream {
        let mut stream = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => i64::from(width),
                "Height" => i64::from(height),
                "BitsPerComponent" => 8,
                "Filter" => "DCTDecode",
                "ColorSpace" => "DeviceRGB",
            },
            data,
        );
        stream.allows_compression = false;
        stream
    }

    fn flate_rgb_stream(pixels: Vec<u8>, width: u32, height: u32) -> Stream {
        let mut stream = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => i64::from(width),
                "Height" => i64::from(height),
                "BitsPerComponent" => 8,
                "ColorSpace" => "DeviceRGB",
            },
            pixels,
        );
        stream.compress().unwrap();
        stream
    }

    /// A one-page PDF whose page paints `image` over a `size`-point square.
    fn single_image_pdf(image: Stream, size: f64) -> (Vec<u8>, ObjectId, ObjectId) {
        let mut document = Document::with_version("1.7");
        let pages = document.new_object_id();
        let image_id = document.add_object(image);
        let contents = document.add_object(Stream::new(
            dictionary! {},
            format!("q {size} 0 0 {size} 0 0 cm /Im0 Do Q\n").into_bytes(),
        ));
        let page = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages,
            "MediaBox" => vec![0.into(), 0.into(), size.into(), size.into()],
            "Resources" => dictionary! { "XObject" => dictionary! { "Im0" => image_id } },
            "Contents" => contents,
        });
        finalize_single_page(&mut document, page, pages);
        (save_document(document), image_id, page)
    }

    fn run_pass(bytes: &[u8], json: &str) -> (PassReport, IncrementalDocument) {
        let (source, mut incremental) = incremental_from_bytes(bytes).unwrap();
        let report = recompress_images_in(
            &mut incremental,
            Some(&source as StructuralSource),
            &instructions(json),
        )
        .unwrap();
        (report, incremental)
    }

    fn rewritten(incremental: &IncrementalDocument, id: ObjectId) -> Stream {
        incremental
            .new_document
            .get_object(id)
            .unwrap()
            .as_stream()
            .unwrap()
            .clone()
    }

    #[test]
    fn existing_instruction_shape_still_parses_with_new_defaults() {
        let parsed = instructions(
            r#"{"targetDpi": 200, "quality": 82, "maxByteRatio": 0.9, "skipPages": []}"#,
        );
        assert_eq!(parsed.target_dpi, Some(200.0));
        assert_eq!(parsed.quality, 82);
        assert_eq!(parsed.color_mode, RecompressColorMode::Original);
        assert!(!parsed.recompress_flate_images && !parsed.lossless_only);
        assert!(!parsed.strip_thumbnails);
        let defaults = instructions(r#"{"targetDpi": null, "maxByteRatio": 1}"#);
        assert_eq!(defaults.target_dpi, None);
        assert_eq!(defaults.quality, DEFAULT_QUALITY);
        for invalid in [
            r#"{"targetDpi": 35, "maxByteRatio": 1}"#,
            r#"{"quality": 0, "maxByteRatio": 1}"#,
            r#"{"maxByteRatio": 0}"#,
            r#"{"colorMode": "sepia", "maxByteRatio": 1}"#,
        ] {
            let parsed: Result<RecompressImagesFile> =
                parse_json_sidecar_bytes(invalid.as_bytes(), "recompress-images instructions");
            assert!(
                parsed.and_then(validate_recompress_images).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn null_target_dpi_reencodes_a_300_dpi_jpeg_at_quality_without_resampling() {
        let jpeg = encode_rgb_jpeg(&photo_rgb(300, 300), 300, 300, 95);
        // 300 pixels over one inch.
        let (bytes, image, _) = single_image_pdf(jpeg_stream(jpeg, 300, 300), 72.0);
        let (report, incremental) = run_pass(
            &bytes,
            r#"{"targetDpi": null, "quality": 50, "maxByteRatio": 0.95}"#,
        );
        assert!(report.changed);
        assert_eq!(report.json["images"][0]["outcome"], "recompressed");
        assert_eq!(report.json["images"][0]["method"], "jpeg-recompress");
        assert_eq!(report.json["summary"]["jpegRecompressed"], 1);
        let stream = rewritten(&incremental, image);
        assert_eq!(stream.dict.get(b"Width").unwrap().as_i64().unwrap(), 300);
        assert_eq!(stream.dict.get(b"Height").unwrap().as_i64().unwrap(), 300);
        let metadata = evb_image_codecs::jpeg::parse_jpeg_metadata(&stream.content).unwrap();
        assert_eq!((metadata.width, metadata.height), (300, 300));

        // A target resolution still shrinks the same image.
        let (_, incremental) = run_pass(
            &bytes,
            r#"{"targetDpi": 150, "quality": 50, "maxByteRatio": 0.95}"#,
        );
        let stream = rewritten(&incremental, image);
        assert_eq!(stream.dict.get(b"Width").unwrap().as_i64().unwrap(), 150);
    }

    #[test]
    fn grayscale_mode_stores_a_color_jpeg_as_one_device_gray_channel() {
        let jpeg = encode_rgb_jpeg(&photo_rgb(64, 64), 64, 64, 95);
        let (bytes, image, _) = single_image_pdf(jpeg_stream(jpeg, 64, 64), 72.0);
        let (report, incremental) = run_pass(
            &bytes,
            r#"{"quality": 70, "maxByteRatio": 1, "colorMode": "grayscale"}"#,
        );
        assert_eq!(report.json["images"][0]["outcome"], "recompressed");
        let stream = rewritten(&incremental, image);
        assert_eq!(
            stream.dict.get(b"ColorSpace").unwrap().as_name().unwrap(),
            b"DeviceGray"
        );
        let metadata = evb_image_codecs::jpeg::parse_jpeg_metadata(&stream.content).unwrap();
        assert_eq!(metadata.components, 1);

        // Without the request the same image keeps its color.
        let (_, incremental) = run_pass(&bytes, r#"{"quality": 70, "maxByteRatio": 1}"#);
        let stream = rewritten(&incremental, image);
        assert_eq!(
            stream.dict.get(b"ColorSpace").unwrap().as_name().unwrap(),
            b"DeviceRGB"
        );
    }

    #[test]
    fn flate_photos_become_jpeg_but_crisp_screenshots_stay_flate() {
        let (photo, photo_image, _) =
            single_image_pdf(flate_rgb_stream(photo_rgb(128, 128), 128, 128), 72.0);
        let (report, incremental) = run_pass(
            &photo,
            r#"{"quality": 82, "maxByteRatio": 0.9, "recompressFlateImages": true}"#,
        );
        assert_eq!(report.json["images"][0]["outcome"], "recompressed");
        assert_eq!(report.json["images"][0]["method"], "flate-to-jpeg");
        assert_eq!(report.json["summary"]["flateConverted"], 1);
        let stream = rewritten(&incremental, photo_image);
        assert_eq!(
            stream.dict.get(b"Filter").unwrap().as_name().unwrap(),
            b"DCTDecode"
        );
        assert!(!stream.dict.has(b"DecodeParms"));
        assert_eq!(
            stream.dict.get(b"ColorSpace").unwrap().as_name().unwrap(),
            b"DeviceRGB"
        );
        let metadata = evb_image_codecs::jpeg::parse_jpeg_metadata(&stream.content).unwrap();
        assert_eq!(
            (metadata.width, metadata.height, metadata.components),
            (128, 128, 3)
        );

        // Off by default.
        let (report, _) = run_pass(&photo, r#"{"quality": 82, "maxByteRatio": 0.9}"#);
        assert_eq!(report.json["images"][0]["outcome"], "unsupported");
        assert!(!report.changed);

        let (screenshot, _, _) =
            single_image_pdf(flate_rgb_stream(screenshot_rgb(128, 128), 128, 128), 72.0);
        let (report, _) = run_pass(
            &screenshot,
            r#"{"quality": 82, "maxByteRatio": 0.9, "recompressFlateImages": true}"#,
        );
        assert_eq!(report.json["images"][0]["outcome"], "not-smaller");
        assert_eq!(report.json["summary"]["notSmaller"], 1);
        assert!(!report.changed);
    }

    #[test]
    fn flate_conversion_rejects_masks_matte_stencils_and_decode_arrays() {
        let cases: [(&str, Object); 5] = [
            (
                "Mask",
                vec![
                    0.into(),
                    10.into(),
                    0.into(),
                    10.into(),
                    0.into(),
                    10.into(),
                ]
                .into(),
            ),
            ("SMask", Object::Reference((999, 0))),
            ("Matte", vec![0.into(), 0.into(), 0.into()].into()),
            ("ImageMask", Object::Boolean(false)),
            (
                "Decode",
                vec![0.into(), 1.into(), 0.into(), 1.into(), 0.into(), 1.into()].into(),
            ),
        ];
        for (key, value) in cases {
            let mut stream = flate_rgb_stream(photo_rgb(64, 64), 64, 64);
            stream.dict.set(key, value);
            let (bytes, _, _) = single_image_pdf(stream, 72.0);
            let (report, _) = run_pass(
                &bytes,
                r#"{"quality": 82, "maxByteRatio": 1, "recompressFlateImages": true}"#,
            );
            assert_eq!(report.json["images"][0]["outcome"], "unsupported", "{key}");
            assert!(!report.changed, "{key}");
        }
    }

    fn jpeg_segment(marker: u8, payload: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0xFF, marker];
        bytes.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
        bytes.extend_from_slice(payload);
        bytes
    }

    #[test]
    fn lossless_pass_strips_jpeg_exif_xmp_and_comments_only() {
        let jpeg = encode_rgb_jpeg(&photo_rgb(32, 32), 32, 32, 90);
        let app2 = jpeg_segment(0xE2, b"ICC_PROFILE\0\x01\x01profile");
        let app14 = jpeg_segment(0xEE, b"Adobe\0\x64\0\0\0\0\x01");
        let mut with_metadata = jpeg[..2].to_vec();
        with_metadata.extend_from_slice(&jpeg_segment(0xE1, b"Exif\0\0II*\0metadata"));
        with_metadata.extend_from_slice(&app2);
        with_metadata.extend_from_slice(&jpeg_segment(0xFE, b"scanner comment"));
        with_metadata.extend_from_slice(&jpeg_segment(
            0xE1,
            b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta/>",
        ));
        with_metadata.extend_from_slice(&app14);
        with_metadata.extend_from_slice(&jpeg[2..]);
        let mut expected = jpeg[..2].to_vec();
        expected.extend_from_slice(&app2);
        expected.extend_from_slice(&app14);
        expected.extend_from_slice(&jpeg[2..]);

        let (bytes, image, _) = single_image_pdf(jpeg_stream(with_metadata, 32, 32), 72.0);
        let (report, incremental) = run_pass(
            &bytes,
            r#"{"targetDpi": 36, "quality": 1, "maxByteRatio": 1, "losslessOnly": true, "colorMode": "grayscale"}"#,
        );
        assert_eq!(report.json["images"][0]["method"], "jpeg-metadata-strip");
        assert_eq!(report.json["summary"]["losslessJpegStripped"], 1);
        let stream = rewritten(&incremental, image);
        assert_eq!(stream.content, expected);
        assert_eq!(stream.dict.get(b"Width").unwrap().as_i64().unwrap(), 32);
        assert_eq!(
            stream.dict.get(b"ColorSpace").unwrap().as_name().unwrap(),
            b"DeviceRGB"
        );

        // A JPEG with nothing to strip keeps its bytes.
        let (bytes, _, _) = single_image_pdf(jpeg_stream(jpeg, 32, 32), 72.0);
        let (report, _) = run_pass(&bytes, r#"{"maxByteRatio": 1, "losslessOnly": true}"#);
        assert_eq!(report.json["images"][0]["outcome"], "not-smaller");
        assert!(!report.changed);
    }

    const BILEVEL_WIDTH: u32 = 101;
    const BILEVEL_HEIGHT: u32 = 96;

    /// Repeated glyph-like blocks in a non-byte-aligned width: set bits mark
    /// painted black.
    fn painted_bilevel() -> Vec<u8> {
        let stride = BILEVEL_WIDTH.div_ceil(8) as usize;
        let mut rows = vec![0u8; stride * BILEVEL_HEIGHT as usize];
        for y in 0..BILEVEL_HEIGHT as usize {
            for x in 0..BILEVEL_WIDTH as usize {
                let glyph = (x % 9 < 6) && (y % 12 < 8) && ((x / 9 + y / 12) % 3 != 1);
                let stroke = x % 9 == 0 || y % 12 == 0 || (x % 9 == y % 12);
                if glyph && stroke {
                    rows[y * stride + x / 8] |= 0x80 >> (x % 8);
                }
            }
        }
        rows
    }

    fn inverted_bits(rows: &[u8]) -> Vec<u8> {
        let stride = BILEVEL_WIDTH.div_ceil(8) as usize;
        let tail = 0xFFu8 << (8 - BILEVEL_WIDTH % 8);
        let mut inverted: Vec<u8> = rows.iter().map(|byte| !byte).collect();
        for row in inverted.chunks_exact_mut(stride) {
            *row.last_mut().unwrap() &= tail;
        }
        inverted
    }

    /// Which pixels a one-bit image stream paints black, decoded with the
    /// shared PDF sample decoders and its `/Decode` array.
    fn painted_black(dict: &Dictionary, data: &[u8]) -> Vec<bool> {
        let (width, height) = (BILEVEL_WIDTH, BILEVEL_HEIGHT);
        let stride = width.div_ceil(8) as usize;
        let filter = dict
            .get(b"Filter")
            .ok()
            .and_then(|filter| filter.as_name().ok())
            .map(<[u8]>::to_vec);
        let samples = match filter.as_deref() {
            None => data.to_vec(),
            Some(b"FlateDecode") => Stream::new(dict.clone(), data.to_vec())
                .decompressed_content()
                .unwrap(),
            Some(b"CCITTFaxDecode") => {
                let parms = dict.get(b"DecodeParms").unwrap().as_dict().unwrap();
                let black_is_1 = parms
                    .get(b"BlackIs1")
                    .and_then(Object::as_bool)
                    .unwrap_or(false);
                evb_image_codecs::pdf_image_samples::decode_ccitt_g4(
                    data,
                    width,
                    height,
                    black_is_1,
                    1 << 20,
                )
                .unwrap()
                .data
            }
            Some(b"JBIG2Decode") => {
                evb_image_codecs::pdf_image_samples::decode_jbig2_generic(
                    data,
                    width,
                    height,
                    1 << 20,
                )
                .unwrap()
                .data
            }
            Some(other) => panic!("unexpected filter {}", String::from_utf8_lossy(other)),
        };
        let inverted = dict
            .get(b"Decode")
            .ok()
            .and_then(|decode| decode.as_array().ok())
            .is_some_and(|decode| object_to_f64(&decode[0]).unwrap() == 1.0);
        let mut pixels = Vec::new();
        for y in 0..height as usize {
            for x in 0..width as usize {
                let sample_one = samples[y * stride + x / 8] & (0x80 >> (x % 8)) != 0;
                // Sample 0 paints black under the default Decode.
                pixels.push(sample_one == inverted);
            }
        }
        pixels
    }

    fn bilevel_stream(entries: Dictionary, data: Vec<u8>) -> Stream {
        let mut dict = dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => i64::from(BILEVEL_WIDTH),
            "Height" => i64::from(BILEVEL_HEIGHT),
            "BitsPerComponent" => 1,
            "ColorSpace" => "DeviceGray",
        };
        for (key, value) in entries {
            dict.set(key, value);
        }
        let mut stream = Stream::new(dict, data);
        stream.allows_compression = false;
        stream
    }

    #[test]
    fn lossless_bilevel_reencoding_keeps_every_painted_pixel_for_each_polarity() {
        let painted = painted_bilevel();
        let expected: Vec<bool> = {
            let stride = BILEVEL_WIDTH.div_ceil(8) as usize;
            (0..BILEVEL_HEIGHT as usize)
                .flat_map(|y| {
                    let painted = &painted;
                    (0..BILEVEL_WIDTH as usize)
                        .map(move |x| painted[y * stride + x / 8] & (0x80 >> (x % 8)) != 0)
                })
                .collect()
        };
        let decode = |inverted: bool| -> Object {
            if inverted {
                vec![1.into(), 0.into()].into()
            } else {
                vec![0.into(), 1.into()].into()
            }
        };
        let mut sources = Vec::new();
        // Uncompressed samples: sample 1 is white unless Decode inverts.
        for inverted in [false, true] {
            let samples = if inverted {
                painted.clone()
            } else {
                inverted_bits(&painted)
            };
            sources.push((
                format!("raw decode-inverted={inverted}"),
                bilevel_stream(dictionary! { "Decode" => decode(inverted) }, samples),
            ));
        }
        let mut flate = bilevel_stream(dictionary! {}, inverted_bits(&painted));
        flate.allows_compression = true;
        flate.compress().unwrap();
        sources.push(("flate".to_string(), flate));
        // Group 4 data codes black runs; BlackIs1 and Decode pick what paints.
        for black_is_1 in [false, true] {
            for inverted in [false, true] {
                let coded = if black_is_1 == inverted {
                    painted.clone()
                } else {
                    inverted_bits(&painted)
                };
                let data = evb_image_codecs::bilevel::encode_ccitt_g4(
                    &coded,
                    BILEVEL_WIDTH,
                    BILEVEL_HEIGHT,
                )
                .unwrap();
                sources.push((
                    format!("ccitt black-is-1={black_is_1} decode-inverted={inverted}"),
                    bilevel_stream(
                        dictionary! {
                            "Filter" => "CCITTFaxDecode",
                            "DecodeParms" => dictionary! {
                                "K" => -1,
                                "Columns" => i64::from(BILEVEL_WIDTH),
                                "Rows" => i64::from(BILEVEL_HEIGHT),
                                "BlackIs1" => black_is_1,
                            },
                            "Decode" => decode(inverted),
                        },
                        data,
                    ),
                ));
            }
        }
        for (label, source) in sources {
            assert_eq!(
                painted_black(&source.dict, &source.content),
                expected,
                "fixture {label}"
            );
            let (bytes, image, _) = single_image_pdf(source, 72.0);
            let (report, incremental) =
                run_pass(&bytes, r#"{"maxByteRatio": 1, "losslessOnly": true}"#);
            assert_eq!(
                report.json["images"][0]["outcome"], "recompressed",
                "{label}"
            );
            assert_eq!(
                report.json["summary"]["losslessBilevelReencoded"], 1,
                "{label}"
            );
            let stream = rewritten(&incremental, image);
            assert!(
                matches!(
                    stream.dict.get(b"Filter").unwrap().as_name().unwrap(),
                    b"JBIG2Decode" | b"CCITTFaxDecode"
                ),
                "{label}"
            );
            assert_eq!(
                painted_black(&stream.dict, &stream.content),
                expected,
                "{label}"
            );
        }
    }

    #[test]
    fn lossless_bilevel_reencoding_skips_stencils_and_masked_images() {
        let raw = inverted_bits(&painted_bilevel());
        for (key, value) in [
            ("ImageMask", Object::Boolean(true)),
            ("SMask", Object::Reference((999, 0))),
            ("Mask", vec![0.into(), 0.into()].into()),
        ] {
            let mut stream = bilevel_stream(dictionary! {}, raw.clone());
            stream.dict.set(key, value);
            let (bytes, _, _) = single_image_pdf(stream, 72.0);
            let (report, _) = run_pass(&bytes, r#"{"maxByteRatio": 1, "losslessOnly": true}"#);
            assert_eq!(report.json["images"][0]["outcome"], "unsupported", "{key}");
            assert!(!report.changed, "{key}");
        }
    }

    #[test]
    fn strip_thumbnails_removes_page_thumb_entries_only_when_asked() {
        let jpeg = encode_rgb_jpeg(&photo_rgb(16, 16), 16, 16, 60);
        let (bytes, _, page) = {
            let mut document = Document::with_version("1.7");
            let pages = document.new_object_id();
            let image_id = document.add_object(jpeg_stream(jpeg, 16, 16));
            let thumb = document.add_object(Stream::new(dictionary! {}, vec![0u8; 48]));
            let contents = document.add_object(Stream::new(
                dictionary! {},
                b"q 72 0 0 72 0 0 cm /Im0 Do Q\n".to_vec(),
            ));
            let page = document.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages,
                "MediaBox" => vec![0.into(), 0.into(), 72.into(), 72.into()],
                "Resources" => dictionary! { "XObject" => dictionary! { "Im0" => image_id } },
                "Contents" => contents,
                "Thumb" => thumb,
                "PieceInfo" => dictionary! { "App" => dictionary! {} },
            });
            finalize_single_page(&mut document, page, pages);
            (save_document(document), image_id, page)
        };
        let (report, incremental) = run_pass(
            &bytes,
            r#"{"maxByteRatio": 0.01, "losslessOnly": true, "stripThumbnails": true}"#,
        );
        assert!(report.changed);
        assert_eq!(report.json["summary"]["thumbnailsStripped"], 1);
        let rewritten_page = incremental.new_document.get_dictionary(page).unwrap();
        assert!(!rewritten_page.has(b"Thumb"));
        assert!(rewritten_page.has(b"PieceInfo"));
        assert!(rewritten_page.has(b"Contents"));

        let (report, incremental) =
            run_pass(&bytes, r#"{"maxByteRatio": 0.01, "losslessOnly": true}"#);
        assert!(!report.changed);
        assert!(incremental.new_document.get_dictionary(page).is_err());
    }

    #[test]
    fn png_predicted_flate_images_recompress_in_both_lossy_and_lossless_passes() {
        // Lossy 8-bit RGB with PNG predictor 15 (1 filter byte per scanline).
        let (width, height) = (64usize, 64usize);
        let raw_rgb = photo_rgb(width as u32, height as u32);
        let mut predicted_rgb = Vec::with_capacity(raw_rgb.len() + height);
        for row in raw_rgb.chunks_exact(width * 3) {
            predicted_rgb.push(0); // PNG None filter
            predicted_rgb.extend_from_slice(row);
        }
        let mut rgb_stream = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => width as i64,
                "Height" => height as i64,
                "BitsPerComponent" => 8,
                "ColorSpace" => "DeviceRGB",
            },
            predicted_rgb,
        );
        rgb_stream.compress().unwrap();
        rgb_stream.dict.set(
            "DecodeParms",
            dictionary! {
                "Predictor" => 15,
                "Colors" => 3,
                "BitsPerComponent" => 8,
                "Columns" => width as i64,
            },
        );
        let (rgb_pdf, _, _) = single_image_pdf(rgb_stream, 72.0);
        let (rgb_report, _) = run_pass(
            &rgb_pdf,
            r#"{"quality": 80, "maxByteRatio": 0.9, "recompressFlateImages": true}"#,
        );
        assert!(rgb_report.changed);
        assert_eq!(rgb_report.json["images"][0]["outcome"], "recompressed");
        assert_eq!(rgb_report.json["summary"]["flateConverted"], 1);

        // Lossless 1-bit Flate with PNG predictor 15.
        let bilevel_raw = inverted_bits(&painted_bilevel());
        let b_stride = 101usize.div_ceil(8);
        let b_height = bilevel_raw.len() / b_stride;
        let mut predicted_bw = Vec::with_capacity(bilevel_raw.len() + b_height);
        for row in bilevel_raw.chunks_exact(b_stride) {
            predicted_bw.push(0);
            predicted_bw.extend_from_slice(row);
        }
        let mut bw_stream = bilevel_stream(dictionary! {}, predicted_bw);
        bw_stream.allows_compression = true;
        bw_stream.compress().unwrap();
        bw_stream.dict.set(
            "DecodeParms",
            dictionary! {
                "Predictor" => 15,
                "Colors" => 1,
                "BitsPerComponent" => 1,
                "Columns" => 101,
            },
        );
        let (bw_pdf, _, _) = single_image_pdf(bw_stream, 72.0);
        let (bw_report, _) = run_pass(&bw_pdf, r#"{"maxByteRatio": 1, "losslessOnly": true}"#);
        assert!(bw_report.changed);
        assert_eq!(bw_report.json["images"][0]["outcome"], "recompressed");
        assert_eq!(bw_report.json["summary"]["losslessBilevelReencoded"], 1);
    }

    #[test]
    fn strip_pdfa_removes_catalog_pdfa_claim_and_preserves_other_xmp_metadata() {
        let mut document = Document::with_version("1.7");
        let pages = document.new_object_id();
        let contents = document.add_object(Stream::new(dictionary! {}, b"".to_vec()));
        let page = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            "Resources" => dictionary! {},
            "Contents" => contents,
        });
        document.objects.insert(
            pages,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page)],
                "Count" => 1,
            }),
        );
        let xmp = br#"<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?><x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:creator>Author</dc:creator></rdf:Description><rdf:Description rdf:about="" xmlns:pdfaid="http://www.aiim.org/pdfa/ns/id/"><pdfaid:part>3</pdfaid:part><pdfaid:conformance>B</pdfaid:conformance></rdf:Description></rdf:RDF></x:xmpmeta>"#;
        let mut meta_stream = Stream::new(
            dictionary! { "Type" => "Metadata", "Subtype" => "XML" },
            xmp.to_vec(),
        );
        meta_stream.allows_compression = true;
        meta_stream.compress().unwrap();
        let meta_id = document.add_object(meta_stream);
        let catalog = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages,
            "Metadata" => meta_id,
        });
        document.trailer.set("Root", catalog);
        let bytes = save_document(document);

        let before = crate::conformance::pdf_conformance_facts_from_source(
            &bytes.as_slice(),
            bytes.len() as u64,
            false,
        )
        .unwrap();
        assert_eq!(before.pdfa_level.as_deref(), Some("PDF/A-3B"));

        // Without stripPdfa, the pass leaves the PDF/A claim untouched.
        let (unchanged_report, _) = run_pass(
            &bytes,
            r#"{"maxByteRatio": 1, "losslessOnly": true, "skipPages": [1]}"#,
        );
        assert!(!unchanged_report.changed);

        // With stripPdfa, the pass writes an incremental update clearing PDF/A.
        let result = recompress_images_bytes(
            &bytes,
            br#"{"maxByteRatio": 1, "losslessOnly": true, "skipPages": [1], "stripPdfa": true}"#,
        )
        .unwrap();
        assert!(!result.data.is_empty());
        let mut updated = bytes.clone();
        updated.extend_from_slice(&result.data);

        let after = crate::conformance::pdf_conformance_facts_from_source(
            &updated.as_slice(),
            updated.len() as u64,
            false,
        )
        .unwrap();
        assert_eq!(after.pdfa_level, None);
        assert_eq!(
            after.pdfa_metadata_reason,
            crate::conformance::PdfaMetadataReason::NoClaim
        );
        let reloaded = Document::load_mem(&updated).unwrap();
        let root_id = reloaded
            .trailer
            .get(b"Root")
            .unwrap()
            .as_reference()
            .unwrap();
        let new_meta_id = reloaded
            .get_dictionary(root_id)
            .unwrap()
            .get(b"Metadata")
            .unwrap()
            .as_reference()
            .unwrap();
        let new_meta = reloaded
            .get_object(new_meta_id)
            .unwrap()
            .as_stream()
            .unwrap();
        let new_meta_text = std::str::from_utf8(&new_meta.content).unwrap();
        assert!(new_meta_text.contains("<dc:creator>Author</dc:creator>"));
        assert!(!new_meta_text.contains("pdfaid"));
    }
}
