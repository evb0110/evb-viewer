//! Sparse single-page range loader for the native PDF viewer (op 52).
//!
//! Unlike `ScanCleanupSourceSession::open`, which eagerly loads every node in
//! the document page tree, `load_viewer_page_source` walks only the requested
//! page's branch through `TargetedLoader`, verifies the resolved `ObjectId`
//! against `PageTreeResolver` over the sparse tree, skips heavy page loading
//! when the page is immediately declined due to `/Annots` or `/Group`, and
//! otherwise loads `/Contents`, `/Resources`, optional content / output
//! intents, and `/Font` dictionary subgraphs (keeping all binary streams as
//! unread byte-range skeletons).

use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reference {
    num: u32,
    gen: u16,
}

const PAGE_GEOMETRY_INHERITED_KEYS: &[&[u8]] = &[b"MediaBox", b"CropBox", b"Rotate", b"UserUnit"];

const FONT_SHALLOW_KEYS: &[&[u8]] = &[
    b"Type",
    b"Subtype",
    b"BaseFont",
    b"Name",
    b"FirstChar",
    b"LastChar",
    b"Widths",
    b"DW",
    b"W",
    b"DW2",
    b"W2",
    b"FontBBox",
    b"FontMatrix",
    b"MissingWidth",
];

const FONT_DESCRIPTOR_KEYS: &[&[u8]] = &[
    b"Type",
    b"FontName",
    b"FontFamily",
    b"FontStretch",
    b"FontWeight",
    b"Flags",
    b"FontBBox",
    b"ItalicAngle",
    b"Ascent",
    b"Descent",
    b"Leading",
    b"CapHeight",
    b"XHeight",
    b"StemV",
    b"StemH",
    b"AvgWidth",
    b"MaxWidth",
    b"MissingWidth",
    b"CharSet",
];

const FONT_FILE_KEYS: &[&[u8]] = &[b"FontFile", b"FontFile2", b"FontFile3"];
const FONT_FILE_META_KEYS: &[&[u8]] = &[b"Subtype", b"Length1", b"Length2", b"Length3"];
const MAX_VIEWER_RESOURCE_FORM_DEPTH: usize = 16;
const MAX_VIEWER_FONT_DEPTH: usize = 8;
const MAX_VIEWER_CMAP_DEPTH: usize = 4;
use crate::viewer_text::MAX_RESOURCE_ENTRIES as MAX_VIEWER_TEXT_RESOURCE_ENTRIES;

#[path = "viewer_annotations.rs"]
mod annotations;
#[path = "viewer_appearances.rs"]
mod appearances;
#[path = "viewer_data.rs"]
mod data;
#[path = "viewer_dpi.rs"]
mod dpi;
#[path = "viewer_layers.rs"]
mod layers;
#[path = "viewer_slice.rs"]
mod slice;
#[path = "viewer_stamp.rs"]
mod stamp;
#[cfg(test)]
pub(crate) use appearances::read_viewer_slice;
pub(crate) use appearances::read_viewer_slice_with_prefix;
#[path = "viewer_structure.rs"]
mod structure;
#[cfg(test)]
pub(crate) use data::read_viewer_data;
pub(crate) use data::read_viewer_data_with_prefix;

const MAX_WIDGET_PARENT_DEPTH: usize = 32;

/// A field is inherited from the widget outwards. Parent links are the only
/// edges needed by both metadata queries and page appearance synthesis.
fn collect_widget_chain<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    widget_dict: &Dictionary,
    remaining: &mut usize,
) -> Result<Option<Vec<Dictionary>>> {
    let mut chain = vec![widget_dict.clone()];
    let mut seen = HashSet::new();
    let mut next_parent = widget_dict
        .get(b"Parent")
        .ok()
        .and_then(|v| v.as_reference().ok());

    for _ in 0..MAX_WIDGET_PARENT_DEPTH {
        let Some(parent_id) = next_parent else {
            return Ok(Some(chain));
        };
        if *remaining == 0 {
            return Ok(None);
        }
        *remaining -= 1;
        let resolved_id = target.resolve_object_id(parent_id)?;
        if !seen.insert(resolved_id) {
            return Ok(None);
        }
        let Some(Object::Dictionary(parent_dict)) =
            target.document.objects.get(&resolved_id).cloned()
        else {
            return Ok(Some(chain));
        };
        if matches!(
            parent_dict.get(b"Type").and_then(Object::as_name),
            Ok(b"Page" | b"Pages" | b"Catalog")
        ) {
            return Ok(Some(chain));
        }
        next_parent = parent_dict
            .get(b"Parent")
            .ok()
            .and_then(|v| v.as_reference().ok());
        chain.push(parent_dict);
    }

    Ok(next_parent.is_none().then_some(chain))
}

/// PDF null entries act like missing keys, including indirect nulls.
fn inherited_value<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    chain: &[Dictionary],
    key: &[u8],
) -> Result<Option<Object>> {
    for dict in chain {
        if let Ok(raw) = dict.get(key) {
            let value = target.ensure_resolved_object(raw.clone())?;
            if !value.is_null() {
                return Ok(Some(value));
            }
        }
    }
    Ok(None)
}

pub(crate) fn has_annotations(doc: &Document, page: &Dictionary) -> bool {
    page.get(b"Annots")
        .is_ok_and(|value| match doc.resolved(value) {
            Ok(Object::Null) => false,
            Ok(Object::Array(items)) => !items.is_empty(),
            _ => true,
        })
}

/// The display list must include every visible appearance or decline the page.
pub(crate) fn viewer_page_needs_appearance(doc: &Document, page: &Dictionary) -> bool {
    crate::scan_cleanup_pdf::viewer::page_group_is_unsupported(doc, page)
        || has_annotations(doc, page)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PageRead<'a> {
    Geometry,
    SourceDpi,
    Text { annotations: bool },
    Paint,
    Image(&'a [u8]),
}

fn viewer_index<S: ByteSource + ?Sized>(
    bytes: &S,
    len: u64,
    headers: ObjectHeaders,
) -> Result<(Reader<'_, S>, XrefIndex)> {
    let mut reader = Reader::new(bytes, len)?;
    reader.track_reals = false;
    reader.object_headers = headers;
    let index = reader.index()?;
    if index
        .trailer
        .get(b"Encrypt")
        .is_ok_and(|value| !matches!(value, Object::Null))
    {
        return Err(domain_error(
            NativeErrorCode::Encrypted,
            "Range-backed viewer reads require decrypted input",
        ));
    }
    Ok((reader, index))
}

/// Loads only the requested 1-based `page_number`'s page-tree branch,
/// `/Contents`, `/Resources` (including inherited `/Font` and descendant font
/// metadata/stream skeletons), and required catalog metadata (`OutputIntents`,
/// `OCProperties`) via `TargetedLoader`.
///
/// Encrypted PDFs are refused from the cross-reference index. Pages carrying
/// `/Annots` or `/Group` preserve those keys on the loaded page dictionary and
/// skip `/Contents`, `/Resources`, font, and catalog auxiliary loading so the
/// viewer can decline them without extra range reads.
pub(crate) fn load_viewer_page_source<S: ByteSource>(
    bytes: S,
    len: u64,
    page_number: u32,
) -> Result<(SourcePdf<S>, ObjectId)> {
    read_page(bytes, len, page_number, PageRead::Paint)
}

/// Loads only the minimal metadata required by `OP_DECODE_PAGE_IMAGE_FILE`
/// (op 53): the requested page's tree branch, catalog `/OutputIntents`, and
/// the single `/Resources` -> Form -> Image chain named by `resource_path`.
/// Skips `/Contents`, `/Font`, `/ExtGState`, `/Properties`, `/OCProperties`,
/// page geometry inheritance, and sibling `/XObject` resources.
pub(crate) fn load_viewer_image_source<S: ByteSource>(
    bytes: S,
    len: u64,
    page_number: u32,
    resource_path: &[u8],
) -> Result<(SourcePdf<S>, ObjectId)> {
    read_page(bytes, len, page_number, PageRead::Image(resource_path))
}

/// Sparsely loads the requested 1-based `page_number` for text extraction,
/// optionally loading visible annotation `/AP /N` metadata and resources while
/// keeping all stream bodies as unread byte-range skeletons.
fn load_viewer_page_text_source<S: ByteSource>(
    bytes: S,
    len: u64,
    page_number: u32,
    include_annotation_text: bool,
) -> Result<(SourcePdf<S>, ObjectId)> {
    read_page(
        bytes,
        len,
        page_number,
        PageRead::Text {
            annotations: include_annotation_text,
        },
    )
}

const VIEWER_SESSION_OBJECT_STREAM_CACHE_BYTES: usize = 8 * 1024 * 1024;
const VIEWER_SESSION_PAGE_TREE_CACHE_MAX_OBJECTS: usize = 16_384;
const VIEWER_SESSION_PAGE_BRANCH_CACHE_MAX: usize = 16_384;

/// Persistent bounded viewer session owned by `FileRequestRunner`.
///
/// Retains strictly immutable/bounded document state across multi-page viewer
/// requests (`ReadViewerData`, `ReadViewerSlice`, `ReadPageDisplayList`,
/// `DecodePageImageFile`): compact `XrefIndex`, 2 MiB `RangeCacheSource`
/// (zero speculative read-ahead), 8 MiB `ObjectStreamCache`, cached `/Catalog`
/// + `/Pages` tree nodes, and a 10 MiB document-wide `DocumentFontCache`.
pub(crate) struct ViewerSourceSession<S> {
    pub(super) source: RangeCacheSource<S>,
    pub(super) len: u64,
    pub(super) base: u64,
    pub(super) version: String,
    pub(super) viewer_index: Option<XrefIndex>,
    pub(super) standard_index: Option<XrefIndex>,
    pub(super) object_streams: ObjectStreamCache,
    page_tree_doc: Option<(ObjectHeaders, Document)>,
    page_branches: HashMap<(ObjectHeaders, u32), (ObjectId, ObjectId, Vec<ObjectId>)>,
    pub(super) font_cache: crate::viewer_text::DocumentFontCache,
}

impl<S: ByteSource> ViewerSourceSession<S> {
    pub(crate) fn open(source: S, len: u64) -> Result<Self> {
        #[cfg(test)]
        SOURCE_PDF_OPEN_COUNT.with(|count| count.set(count.get().saturating_add(1)));
        let cached = RangeCacheSource::for_session(source);
        let reader = Reader::new(&cached, len)?;
        let base = reader.base;
        let version = reader.version;
        Ok(Self {
            source: cached,
            len,
            base,
            version,
            viewer_index: None,
            standard_index: None,
            object_streams: ObjectStreamCache::for_session(
                VIEWER_SESSION_OBJECT_STREAM_CACHE_BYTES,
            ),
            page_tree_doc: None,
            page_branches: HashMap::new(),
            font_cache: crate::viewer_text::DocumentFontCache::new(),
        })
    }

    pub(crate) fn source_len(&self) -> u64 {
        self.len
    }

    pub(super) fn ensure_index(&mut self, headers: ObjectHeaders) -> Result<()> {
        let slot = match headers {
            ObjectHeaders::Viewer => &mut self.viewer_index,
            ObjectHeaders::Standard => &mut self.standard_index,
        };
        if slot.is_some() {
            return Ok(());
        }
        let reader = Reader {
            bytes: &self.source,
            len: self.len,
            base: self.base,
            version: self.version.clone(),
            strict: false,
            conformance: false,
            track_reals: false,
            object_headers: headers,
        };
        let index = reader.index()?;
        if index
            .trailer
            .get(b"Encrypt")
            .is_ok_and(|value| !matches!(value, Object::Null))
        {
            return Err(domain_error(
                NativeErrorCode::Encrypted,
                "Range-backed viewer reads require decrypted input",
            ));
        }
        *slot = Some(index);
        Ok(())
    }

    fn index_for(&self, headers: ObjectHeaders) -> &XrefIndex {
        match headers {
            ObjectHeaders::Viewer => self.viewer_index.as_ref().expect("viewer index ensured"),
            ObjectHeaders::Standard => self
                .standard_index
                .as_ref()
                .expect("standard index ensured"),
        }
    }

    /// Resolves and verifies `page_number`'s branch through the session's
    /// cached `/Catalog` + `/Pages` tree, then seeds `target` with ONLY the
    /// catalog, stripped ancestor `/Pages` dicts (omitting giant `/Kids` arrays),
    /// and the target `/Page` object.
    pub(super) fn resolve_page_branch_into(
        &mut self,
        page_number: u32,
        headers: ObjectHeaders,
    ) -> Result<(TargetedParts, ObjectId, ObjectId, Vec<ObjectId>)> {
        self.ensure_index(headers)?;
        let cached_branch = self.page_branches.get(&(headers, page_number)).cloned();

        let (verified_page_id, resolved_page_id, ancestors, extracted_page_objs) = if let Some((
            verified,
            resolved,
            ancestors,
        )) =
            cached_branch
        {
            (verified, resolved, ancestors, Vec::new())
        } else {
            let mut pt_doc = match self.page_tree_doc.take() {
                Some((h, doc))
                    if h == headers
                        && doc.objects.len() < VIEWER_SESSION_PAGE_TREE_CACHE_MAX_OBJECTS =>
                {
                    doc
                }
                _ => {
                    let index = self.index_for(headers);
                    let mut doc = Document::with_version(self.version.clone());
                    doc.max_id = index.max_number;
                    doc.reference_table = Xref::new(doc.max_id.saturating_add(1), index.xref_type);
                    doc.trailer = index.trailer.clone();
                    doc
                }
            };
            let index = match headers {
                ObjectHeaders::Viewer => self.viewer_index.as_ref().expect("viewer index ensured"),
                ObjectHeaders::Standard => self
                    .standard_index
                    .as_ref()
                    .expect("standard index ensured"),
            };
            let reader = Reader {
                bytes: &self.source,
                len: self.len,
                base: self.base,
                version: self.version.clone(),
                strict: false,
                conformance: false,
                track_reals: false,
                object_headers: headers,
            };
            let mut loader = Loader::new(&reader, index);
            loader.object_streams = std::mem::take(&mut self.object_streams);
            let mut pt_target = TargetedLoader {
                loader,
                index,
                document: std::mem::take(&mut pt_doc),
                deep_loaded: HashSet::new(),
            };
            let branch_res = (|| -> Result<(ObjectId, ObjectId, Vec<ObjectId>)> {
                let (sparse_page_id, ancestors) = pt_target.load_viewer_page_branch(page_number)?;
                let resolver = PageTreeResolver::new(&pt_target.document)?;
                check_page_count_ceiling(resolver.page_count() as usize)?;
                let verified_page_id = resolver.page_id(&pt_target.document, page_number)?;
                if verified_page_id != sparse_page_id {
                    return Err(page_tree_damaged(
                            format!(
                                "sparse lookup resolved page {page_number} to {}R{}, but PageTreeResolver resolved {}R{}",
                                sparse_page_id.0, sparse_page_id.1, verified_page_id.0, verified_page_id.1
                            )
                            .into(),
                        ));
                }
                let resolved_page_id = pt_target.resolve_object_id(verified_page_id)?;
                Ok((verified_page_id, resolved_page_id, ancestors))
            })();
            self.object_streams = std::mem::take(&mut pt_target.loader.object_streams);
            let mut kept_doc = pt_target.document;
            let (verified_page_id, resolved_page_id, ancestors) = match branch_res {
                Ok(v) => v,
                Err(e) => {
                    self.page_tree_doc = Some((headers, kept_doc));
                    return Err(e);
                }
            };
            // Extract the leaf `/Page` (and any alias) out of the cached page-tree
            // doc so `page_tree_doc` retains only `/Catalog` and `/Pages` nodes.
            let mut extracted = Vec::new();
            if let Some(obj) = kept_doc.objects.remove(&resolved_page_id) {
                extracted.push((resolved_page_id, obj));
            }
            if verified_page_id != resolved_page_id {
                if let Some(obj) = kept_doc.objects.remove(&verified_page_id) {
                    extracted.push((verified_page_id, obj));
                }
            }
            self.page_tree_doc = Some((headers, kept_doc));
            if self.page_branches.len() >= VIEWER_SESSION_PAGE_BRANCH_CACHE_MAX {
                self.page_branches.clear();
            }
            self.page_branches.insert(
                (headers, page_number),
                (verified_page_id, resolved_page_id, ancestors.clone()),
            );
            (verified_page_id, resolved_page_id, ancestors, extracted)
        };

        let index = match headers {
            ObjectHeaders::Viewer => self.viewer_index.as_ref().expect("viewer index ensured"),
            ObjectHeaders::Standard => self
                .standard_index
                .as_ref()
                .expect("standard index ensured"),
        };
        let reader = Reader {
            bytes: &self.source,
            len: self.len,
            base: self.base,
            version: self.version.clone(),
            strict: false,
            conformance: false,
            track_reals: false,
            object_headers: headers,
        };
        let mut target = TargetedLoader::new(&reader, index);
        target.loader.object_streams = std::mem::take(&mut self.object_streams);

        // Seed catalog + stripped ancestor `/Pages` dicts (keeping a 1-entry `/Kids`
        // pointing to the active branch child so `inherited_owner` verifies parent linkage
        // without cloning a huge `/Kids` array).
        if let Some((h, ref pt_doc)) = self.page_tree_doc {
            if h == headers {
                seed_catalog_and_ancestors(
                    pt_doc,
                    &mut target.document,
                    &ancestors,
                    verified_page_id,
                );
            }
        }
        for (id, obj) in extracted_page_objs {
            target.document.objects.insert(id, obj);
        }

        // Ensure leaf page (and catalog/ancestors if cache was cold/evicted) are present.
        let ensure_res = (|| -> Result<()> {
            if let Some(root_id) = target
                .document
                .trailer
                .get(b"Root")
                .ok()
                .and_then(|v| v.as_reference().ok())
            {
                target.resolve_object_id(root_id)?;
            }
            for &anc in &ancestors {
                target.resolve_object_id(anc)?;
            }
            target.load_page_tree_node_id(verified_page_id)?;
            Ok(())
        })();
        self.object_streams = std::mem::take(&mut target.loader.object_streams);
        ensure_res?;
        Ok((
            target.into_parts(),
            verified_page_id,
            resolved_page_id,
            ancestors,
        ))
    }

    fn load_page_parts(
        &mut self,
        page_number: u32,
        purpose: PageRead<'_>,
    ) -> Result<(TargetedParts, ObjectId)> {
        let headers = match purpose {
            PageRead::Geometry | PageRead::SourceDpi | PageRead::Text { .. } => {
                ObjectHeaders::Viewer
            }
            PageRead::Paint | PageRead::Image(_) => ObjectHeaders::Standard,
        };
        let (seed_parts, verified_page_id, resolved_page_id, ancestors) =
            self.resolve_page_branch_into(page_number, headers)?;
        let index = match headers {
            ObjectHeaders::Viewer => self.viewer_index.as_ref().expect("viewer index ensured"),
            ObjectHeaders::Standard => self
                .standard_index
                .as_ref()
                .expect("standard index ensured"),
        };
        let reader = Reader {
            bytes: &self.source,
            len: self.len,
            base: self.base,
            version: self.version.clone(),
            strict: false,
            conformance: false,
            track_reals: false,
            object_headers: headers,
        };
        let mut target = TargetedLoader::new(&reader, index);
        target.document = seed_parts.document;
        target.loader.streams = seed_parts.streams;
        target.loader.reals = seed_parts.reals;
        target.loader.values = seed_parts.xref_budget.values;
        target.loader.object_streams = std::mem::take(&mut self.object_streams);

        let cached_fonts = matches!(purpose, PageRead::Text { .. }).then_some(&self.font_cache);
        let res = populate_page_for_purpose(
            &mut target,
            verified_page_id,
            resolved_page_id,
            &ancestors,
            purpose,
            cached_fonts,
        );
        self.object_streams = std::mem::take(&mut target.loader.object_streams);
        res?;
        Ok((target.into_parts(), verified_page_id))
    }

    pub(super) fn with_page_target<R>(
        &mut self,
        page_number: u32,
        headers: ObjectHeaders,
        f: impl FnOnce(
            &mut TargetedLoader<'_, '_, RangeCacheSource<S>>,
            ObjectId,
            ObjectId,
        ) -> Result<R>,
    ) -> Result<R> {
        let (seed_parts, verified_page_id, resolved_page_id, _ancestors) =
            self.resolve_page_branch_into(page_number, headers)?;
        let index = match headers {
            ObjectHeaders::Viewer => self.viewer_index.as_ref().expect("viewer index ensured"),
            ObjectHeaders::Standard => self
                .standard_index
                .as_ref()
                .expect("standard index ensured"),
        };
        let reader = Reader {
            bytes: &self.source,
            len: self.len,
            base: self.base,
            version: self.version.clone(),
            strict: false,
            conformance: false,
            track_reals: false,
            object_headers: headers,
        };
        let mut target = TargetedLoader::new(&reader, index);
        target.document = seed_parts.document;
        target.loader.streams = seed_parts.streams;
        target.loader.reals = seed_parts.reals;
        target.loader.values = seed_parts.xref_budget.values;
        target.loader.object_streams = std::mem::take(&mut self.object_streams);
        let res = f(&mut target, verified_page_id, resolved_page_id);
        self.object_streams = std::mem::take(&mut target.loader.object_streams);
        res
    }

    pub(super) fn with_document_target<R>(
        &mut self,
        headers: ObjectHeaders,
        f: impl FnOnce(&mut TargetedLoader<'_, '_, RangeCacheSource<S>>) -> Result<R>,
    ) -> Result<R> {
        self.ensure_index(headers)?;
        let index = match headers {
            ObjectHeaders::Viewer => self.viewer_index.as_ref().expect("viewer index ensured"),
            ObjectHeaders::Standard => self
                .standard_index
                .as_ref()
                .expect("standard index ensured"),
        };
        let reader = Reader {
            bytes: &self.source,
            len: self.len,
            base: self.base,
            version: self.version.clone(),
            strict: false,
            conformance: false,
            track_reals: false,
            object_headers: headers,
        };
        let mut target = TargetedLoader::new(&reader, index);
        target.loader.object_streams = std::mem::take(&mut self.object_streams);
        let res = f(&mut target);
        self.object_streams = std::mem::take(&mut target.loader.object_streams);
        res
    }

    pub(crate) fn read_viewer_data_with_prefix(
        &mut self,
        tail: &[u8],
        prefix_len: usize,
    ) -> Result<Vec<u8>> {
        data::read_viewer_data_session(self, tail, prefix_len)
    }

    pub(crate) fn read_viewer_slice_with_prefix(
        &mut self,
        page_number: u32,
        tail: &[u8],
        prefix_len: usize,
    ) -> Result<Vec<u8>> {
        appearances::read_viewer_slice_session(self, page_number, tail, prefix_len)
    }

    pub(crate) fn read_page_display_list(&mut self, page_number: u32) -> Result<Vec<u8>> {
        let (parts, id) = self.load_page_parts(page_number, PageRead::Paint)?;
        let pdf = SourcePdf::from_targeted_parts(parts, &self.source, self.len);
        crate::scan_cleanup_pdf::viewer::viewer_program(&pdf, id)
    }

    pub(crate) fn decode_page_image(
        &mut self,
        tail: &[u8],
        output: &mut impl Write,
    ) -> Result<crate::scan_cleanup_pdf::viewer::images::DecodePageImageReport> {
        let request =
            crate::scan_cleanup_pdf::viewer::images::parse_decode_page_image_request(tail)?;
        let (parts, page_id) = self.load_page_parts(
            request.page_number,
            PageRead::Image(request.resource.as_bytes()),
        )?;
        let pdf = SourcePdf::from_targeted_parts(parts, &self.source, self.len);
        crate::scan_cleanup_pdf::viewer::images::decode_page_image_from_loaded(
            &pdf,
            page_id,
            request.resource.as_bytes(),
            request.max_pixels,
            output,
        )
    }
}

/// Copies `/Catalog` (following alias refs) and the inherited keys of
/// `ancestors` from `src` into `dst`, replacing each ancestor's full `/Kids`
/// array with a single reference to the active branch child so inherited
/// `/MediaBox`/`/CropBox` verification passes without cloning a huge `/Kids` array.
fn seed_catalog_and_ancestors(
    src: &Document,
    dst: &mut Document,
    ancestors: &[ObjectId],
    leaf_page_id: ObjectId,
) {
    if let Some(mut root_id) = src
        .trailer
        .get(b"Root")
        .ok()
        .and_then(|v| v.as_reference().ok())
    {
        for _ in 0..16 {
            let Some(obj) = src.objects.get(&root_id) else {
                break;
            };
            dst.objects.insert(root_id, obj.clone());
            match obj {
                Object::Reference(next) => root_id = *next,
                _ => break,
            }
        }
    }
    const ANCESTOR_KEYS: &[&[u8]] = &[
        b"Type",
        b"Parent",
        b"MediaBox",
        b"CropBox",
        b"Rotate",
        b"UserUnit",
        b"Resources",
    ];
    for (idx, &anc) in ancestors.iter().enumerate() {
        let child_id = ancestors.get(idx + 1).copied().unwrap_or(leaf_page_id);
        let mut current = anc;
        for _ in 0..16 {
            let Some(obj) = src.objects.get(&current) else {
                break;
            };
            match obj {
                Object::Reference(next) => {
                    dst.objects.insert(current, Object::Reference(*next));
                    current = *next;
                }
                Object::Dictionary(dict) => {
                    let mut stripped = Dictionary::new();
                    for &key in ANCESTOR_KEYS {
                        if let Ok(val) = dict.get(key) {
                            stripped.set(key.to_vec(), val.clone());
                        }
                    }
                    if dict.has(b"Kids") {
                        stripped.set(
                            b"Kids".to_vec(),
                            Object::Array(vec![Object::Reference(child_id)]),
                        );
                    }
                    dst.objects.insert(current, Object::Dictionary(stripped));
                    break;
                }
                _ => break,
            }
        }
    }
}

fn populate_page_for_purpose<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    verified_page_id: ObjectId,
    resolved_page_id: ObjectId,
    ancestors: &[ObjectId],
    purpose: PageRead<'_>,
    cached_fonts: Option<&crate::viewer_text::DocumentFontCache>,
) -> Result<()> {
    // Read just the array, never the referenced annotation dictionaries.
    if !matches!(purpose, PageRead::Text { annotations: false }) {
        if let Ok(Object::Reference(id)) = target
            .document
            .get_dictionary(resolved_page_id)?
            .get(b"Annots")
        {
            target.resolve_object_id(*id)?;
        }
    }
    let checks_appearance = matches!(purpose, PageRead::Paint | PageRead::Image(_));
    if checks_appearance
        && !has_annotations(
            &target.document,
            target.document.get_dictionary(resolved_page_id)?,
        )
    {
        if let Ok(group_obj) = target
            .document
            .get_dictionary(resolved_page_id)?
            .get(b"Group")
            .cloned()
        {
            if let Some(Object::Dictionary(group)) = target.try_resolve_object(group_obj)? {
                target.load_dict_keys_shallow(&group, &[b"Type", b"S", b"CS", b"I", b"K"])?;
            }
        }
    }

    let declined = checks_appearance
        && viewer_page_needs_appearance(
            &target.document,
            target.document.get_dictionary(resolved_page_id)?,
        );
    if !declined {
        if !matches!(purpose, PageRead::Image(_)) {
            for branch_id in ancestors
                .iter()
                .copied()
                .chain(std::iter::once(resolved_page_id))
            {
                let resolved_branch_id = target.resolve_object_id(branch_id)?;
                target.load_direct_keys(resolved_branch_id, PAGE_GEOMETRY_INHERITED_KEYS)?;
            }
        }
        match purpose {
            PageRead::Geometry => {}
            PageRead::SourceDpi => {
                target.load_oc_properties()?;
                target.load_output_intents()?;
                target.load_page_for_scan_cleanup(verified_page_id)?;
            }
            PageRead::Text { annotations } => {
                let catalog = target.document.trailer.get(b"Root")?.as_reference()?;
                let catalog = target.resolve_object_id(catalog)?;
                target.load_direct_keys(catalog, &[b"Lang"])?;
                target.load_viewer_page_text_objects(
                    resolved_page_id,
                    ancestors,
                    annotations,
                    cached_fonts,
                )?;
            }
            PageRead::Paint => {
                target.load_output_intents()?;
                target.load_oc_properties()?;
                if let Ok(groups) = target
                    .document
                    .catalog()
                    .and_then(|catalog| catalog.get_deref(b"OCProperties", &target.document))
                    .and_then(Object::as_dict)
                    .and_then(|props| props.get(b"OCGs"))
                    .cloned()
                {
                    target.load_value_shallow_refs(&groups)?;
                }
                target.load_page_for_scan_cleanup(verified_page_id)?;
                target.load_viewer_page_fonts(resolved_page_id, ancestors)?;
            }
            PageRead::Image(resource_path) => {
                target.load_output_intents()?;
                target.load_viewer_image_resource_path(
                    resolved_page_id,
                    ancestors,
                    resource_path,
                )?;
            }
        }
    }
    Ok(())
}

fn read_page<S: ByteSource>(
    bytes: S,
    len: u64,
    page_number: u32,
    purpose: PageRead<'_>,
) -> Result<(SourcePdf<S>, ObjectId)> {
    #[cfg(test)]
    SOURCE_PDF_OPEN_COUNT.with(|count| count.set(count.get().saturating_add(1)));

    let (parts, verified_page_id) = {
        let headers = match purpose {
            PageRead::Geometry | PageRead::SourceDpi | PageRead::Text { .. } => {
                ObjectHeaders::Viewer
            }
            PageRead::Paint | PageRead::Image(_) => ObjectHeaders::Standard,
        };
        let (reader, index) = viewer_index(&bytes, len, headers)?;
        let mut target = TargetedLoader::new(&reader, &index);
        let (sparse_page_id, ancestors) = target.load_viewer_page_branch(page_number)?;

        // Final check: reuse the production `PageTreeResolver` over the sparse
        // tree to confirm exact routing, bounds, depth, and cycle checks.
        let resolver = PageTreeResolver::new(&target.document)?;
        check_page_count_ceiling(resolver.page_count() as usize)?;
        let verified_page_id = resolver.page_id(&target.document, page_number)?;
        if verified_page_id != sparse_page_id {
            return Err(page_tree_damaged(
                format!(
                    "sparse lookup resolved page {page_number} to {}R{}, but PageTreeResolver resolved {}R{}",
                    sparse_page_id.0, sparse_page_id.1, verified_page_id.0, verified_page_id.1
                )
                .into(),
            ));
        }

        let resolved_page_id = target.resolve_object_id(verified_page_id)?;
        populate_page_for_purpose(
            &mut target,
            verified_page_id,
            resolved_page_id,
            &ancestors,
            purpose,
            None,
        )?;
        (target.into_parts(), verified_page_id)
    };

    Ok((
        SourcePdf::from_targeted_parts(parts, bytes, len),
        verified_page_id,
    ))
}

impl<'r, 'a, S: ByteSource + ?Sized> TargetedLoader<'r, 'a, S> {
    /// Resolves and normalizes a page tree node in place without cloning its
    /// dictionary (which may hold a multi-thousand-entry `/Kids` array).
    fn load_page_tree_node_id(&mut self, node_id: ObjectId) -> Result<ObjectId> {
        let mut current_id = node_id;
        let mut alias_hops = HashSet::new();
        for _ in 0..PDF_REFERENCE_LIMIT {
            if !alias_hops.insert(current_id) {
                return Err("PDF page tree contains a reference cycle".into());
            }
            self.ensure_object(current_id)?;
            match self.document.objects.get_mut(&current_id) {
                Some(Object::Reference(next_id)) => current_id = *next_id,
                Some(Object::Dictionary(dict)) => {
                    // Some producers omit /Type. Recover only unambiguous nodes
                    // in this disposable viewer tree, before both the sparse
                    // walk and PageTreeResolver inspect it. Never override a
                    // declared type or relax the writer's page-tree checks.
                    if matches!(dict.get(b"Type"), Err(_) | Ok(Object::Null)) {
                        match (dict.has(b"Kids"), dict.has(b"Count")) {
                            (true, true) => dict.set("Type", "Pages"),
                            (false, false)
                                if dict.has(b"Parent")
                                    && (dict.has(b"Contents")
                                        || dict.has(b"MediaBox")
                                        || dict.has(b"Resources")
                                        || dict.has(b"Annots")) =>
                            {
                                dict.set("Type", "Page");
                            }
                            _ => {}
                        }
                    }
                    return Ok(current_id);
                }
                Some(_) => {
                    return Err(format!(
                        "PDF object {}R{} is not a dictionary",
                        current_id.0, current_id.1
                    )
                    .into())
                }
                None => {
                    return Err(
                        format!("Object {}R{} was not found", current_id.0, current_id.1).into(),
                    )
                }
            }
        }
        Err("PDF reference chain exceeded the dereference limit".into())
    }

    fn page_tree_dict(&self, resolved_id: ObjectId) -> Result<&Dictionary> {
        self.document.get_dictionary(resolved_id).map_err(|_| {
            format!(
                "PDF object {}R{} is not a dictionary",
                resolved_id.0, resolved_id.1
            )
            .into()
        })
    }

    /// Resolves `/Count` on an already-loaded page-tree node dictionary without
    /// cloning the node dictionary.
    fn load_page_tree_count_at(&mut self, resolved_id: ObjectId) -> Result<u64> {
        let direct = match self.page_tree_dict(resolved_id)?.get(b"Count")? {
            Object::Integer(count) => Some(*count),
            Object::Reference(ref_id) => {
                let ref_id = *ref_id;
                let resolved_ref = self.resolve_object_id(ref_id)?;
                match self.document.objects.get(&resolved_ref) {
                    Some(Object::Integer(count)) => Some(*count),
                    _ => return Err("PDF page tree /Count is invalid".into()),
                }
            }
            _ => None,
        };
        let count = direct.ok_or("PDF page tree /Count is invalid")?;
        if count < 0 {
            return Err("PDF page tree /Count must not be negative".into());
        }
        u64::try_from(count).map_err(|_| "PDF page tree /Count is invalid".into())
    }

    /// Resolves `/Kids` on an already-loaded `/Pages` node and returns either
    /// `Ok(None)` when `/Kids` is direct on `resolved_id` (borrowable from the
    /// dictionary) or `Ok(Some(array_id))` when `/Kids` is an indirect array
    /// object in `self.document.objects`. Zero clones of `/Kids`.
    fn ensure_page_tree_kids_location(
        &mut self,
        resolved_id: ObjectId,
    ) -> Result<Option<ObjectId>> {
        match self.page_tree_dict(resolved_id)?.get(b"Kids")? {
            Object::Array(_) => Ok(None),
            Object::Reference(ref_id) => {
                let target_id = self.resolve_object_id(*ref_id)?;
                if matches!(
                    self.document.objects.get(&target_id),
                    Some(Object::Array(_))
                ) {
                    Ok(Some(target_id))
                } else {
                    Err("PDF page tree /Kids must be an array".into())
                }
            }
            _ => Err("PDF page tree /Kids must be an array".into()),
        }
    }

    fn page_tree_kids_slice(
        &self,
        resolved_id: ObjectId,
        kids_loc: Option<ObjectId>,
    ) -> Result<&[Object]> {
        match kids_loc {
            None => self
                .page_tree_dict(resolved_id)?
                .get(b"Kids")?
                .as_array()
                .map(Vec::as_slice)
                .map_err(|_| "PDF page tree /Kids must be an array".into()),
            Some(array_id) => match self.document.objects.get(&array_id) {
                Some(Object::Array(items)) => Ok(items.as_slice()),
                _ => Err("PDF page tree /Kids must be an array".into()),
            },
        }
    }

    fn viewer_root(&mut self) -> Result<(ObjectId, u32)> {
        let root_id = self
            .document
            .trailer
            .get(b"Root")?
            .as_reference()
            .map_err(|_| corrupt("PDF trailer /Root must be an indirect reference"))?;
        let resolved_root = self.resolve_object_id(root_id)?;
        let root_pages_id = self
            .page_tree_dict(resolved_root)?
            .get(b"Pages")?
            .as_reference()
            .map_err(|_| "PDF catalog /Pages must be an indirect reference")?;
        let resolved_pages_id = self.load_page_tree_node_id(root_pages_id)?;
        if page_tree_node_kind(self.page_tree_dict(resolved_pages_id)?)? != PageTreeNodeKind::Pages
        {
            return Err("PDF catalog /Pages must reference a /Pages node".into());
        }
        let root_count = self.load_page_tree_count_at(resolved_pages_id)?;
        let page_count = u32::try_from(root_count)
            .map_err(|_| "PDF page count exceeds the supported integer range")?;
        check_page_count_ceiling(page_count as usize)?;
        Ok((root_pages_id, page_count))
    }

    fn load_viewer_page_branch(&mut self, page_number: u32) -> Result<(ObjectId, Vec<ObjectId>)> {
        let (root_pages_id, page_count) = self.viewer_root()?;
        if page_number == 0 || page_number > page_count {
            return Err(format!(
                "Page {page_number} is outside the document page range 1-{page_count}"
            )
            .into());
        }

        let mut seen_raw = HashSet::new();
        let mut seen_resolved = HashSet::new();
        let mut ancestors = Vec::new();
        let page_id = self.load_page_tree_node_for_index(
            root_pages_id,
            u64::from(page_number - 1),
            &mut seen_raw,
            &mut seen_resolved,
            0,
            &mut ancestors,
        )?;
        Ok((page_id, ancestors))
    }

    fn load_page_tree_node_for_index(
        &mut self,
        node_id: ObjectId,
        target_page_index: u64,
        seen_raw: &mut HashSet<ObjectId>,
        seen_resolved: &mut HashSet<ObjectId>,
        depth: usize,
        ancestors: &mut Vec<ObjectId>,
    ) -> Result<ObjectId> {
        if depth >= PAGE_TREE_DEPTH_LIMIT {
            return Err("PDF page tree exceeded the structural depth limit".into());
        }
        if !seen_raw.insert(node_id) {
            return Err("PDF page tree contains a reference cycle".into());
        }
        let resolved_id = match self.load_page_tree_node_id(node_id) {
            Ok(id) => id,
            Err(error) => {
                seen_raw.remove(&node_id);
                return Err(error);
            }
        };
        if !seen_resolved.insert(resolved_id) {
            seen_raw.remove(&node_id);
            return Err("PDF page tree contains a reference cycle".into());
        }

        let result = self.load_page_tree_node_for_index_inner(
            node_id,
            resolved_id,
            target_page_index,
            seen_raw,
            seen_resolved,
            depth,
            ancestors,
        );

        seen_resolved.remove(&resolved_id);
        seen_raw.remove(&node_id);
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn load_page_tree_node_for_index_inner(
        &mut self,
        node_id: ObjectId,
        resolved_id: ObjectId,
        target_page_index: u64,
        seen_raw: &mut HashSet<ObjectId>,
        seen_resolved: &mut HashSet<ObjectId>,
        depth: usize,
        ancestors: &mut Vec<ObjectId>,
    ) -> Result<ObjectId> {
        match page_tree_node_kind(self.page_tree_dict(resolved_id)?)? {
            PageTreeNodeKind::Page => {
                if target_page_index == 0 {
                    Ok(node_id)
                } else {
                    Err("PDF page tree did not contain the requested page".into())
                }
            }
            PageTreeNodeKind::Pages => {
                let kids_loc = self.ensure_page_tree_kids_location(resolved_id)?;
                let kids_len = self.page_tree_kids_slice(resolved_id, kids_loc)?.len();
                let declared_count = self.load_page_tree_count_at(resolved_id)?;
                if target_page_index >= declared_count {
                    return Err("PDF page tree did not contain the requested page".into());
                }
                let count_matches_kids =
                    declared_count == u64::try_from(kids_len).unwrap_or(u64::MAX);

                // Match `PageTreeResolver::page_id` flat direct indexing when
                // `/Count == /Kids.len()`, loading only the indexed child.
                if count_matches_kids {
                    if let Ok(kid_index) = usize::try_from(target_page_index) {
                        if let Some(kid_id) = self
                            .page_tree_kids_slice(resolved_id, kids_loc)?
                            .get(kid_index)
                            .map(page_tree_child_id)
                            .transpose()?
                        {
                            if seen_raw.contains(&kid_id) {
                                return Err("PDF page tree contains a reference cycle".into());
                            }
                            let resolved_kid_id = self.load_page_tree_node_id(kid_id)?;
                            if seen_resolved.contains(&resolved_kid_id) {
                                return Err("PDF page tree contains a reference cycle".into());
                            }
                            match page_tree_node_kind(self.page_tree_dict(resolved_kid_id)?)? {
                                PageTreeNodeKind::Page => {
                                    ancestors.push(node_id);
                                    return Ok(kid_id);
                                }
                                PageTreeNodeKind::Pages => {
                                    let kid_count =
                                        self.load_page_tree_count_at(resolved_kid_id)?;
                                    if kid_count == 1 {
                                        ancestors.push(node_id);
                                        return self.load_page_tree_node_for_index(
                                            kid_id,
                                            0,
                                            seen_raw,
                                            seen_resolved,
                                            depth + 1,
                                            ancestors,
                                        );
                                    }
                                }
                            }
                        }
                    }
                }

                // Count-aware prefix walk for nested `/Pages` nodes or
                // non-unit children, failing closed on inconsistent counts.
                let mut skipped_pages = 0u64;
                let mut found = None;
                for kid_index in 0..kids_len {
                    let kid_id = page_tree_child_id(
                        &self.page_tree_kids_slice(resolved_id, kids_loc)?[kid_index],
                    )?;
                    let resolved_kid_id = self.load_page_tree_node_id(kid_id)?;
                    let kid_count =
                        match page_tree_node_kind(self.page_tree_dict(resolved_kid_id)?)? {
                            PageTreeNodeKind::Page => 1,
                            PageTreeNodeKind::Pages => {
                                if seen_raw.contains(&kid_id)
                                    || seen_resolved.contains(&resolved_kid_id)
                                {
                                    return Err("PDF page tree contains a reference cycle".into());
                                }
                                self.load_page_tree_count_at(resolved_kid_id)?
                            }
                        };
                    let end = skipped_pages
                        .checked_add(kid_count)
                        .ok_or("PDF page tree page count overflow")?;
                    if end > declared_count {
                        return Err(format!(
                            "PDF page tree node {}R{} declared /Count {declared_count} but children exceed it ({end})",
                            node_id.0, node_id.1
                        )
                        .into());
                    }
                    if kid_index + 1 == kids_len && end != declared_count {
                        return Err(format!(
                            "PDF page tree node {}R{} declared /Count {declared_count} but children total {end}",
                            node_id.0, node_id.1
                        )
                        .into());
                    }
                    if target_page_index < end {
                        found = Some((kid_id, target_page_index - skipped_pages));
                        break;
                    }
                    skipped_pages = end;
                }

                match found {
                    Some((kid_id, sub_index)) => {
                        ancestors.push(node_id);
                        self.load_page_tree_node_for_index(
                            kid_id,
                            sub_index,
                            seen_raw,
                            seen_resolved,
                            depth + 1,
                            ancestors,
                        )
                    }
                    None => Err("PDF page tree did not contain the requested page".into()),
                }
            }
        }
    }

    fn load_viewer_image_resource_path(
        &mut self,
        resolved_page_id: ObjectId,
        ancestors: &[ObjectId],
        resource_path: &[u8],
    ) -> Result<()> {
        // Resolve the nearest non-null inherited `/Resources` along the
        // page-to-root path, matching `resolve_inherited_object`.
        let mut current_resources: Option<Dictionary> = None;
        for node_id in std::iter::once(resolved_page_id).chain(ancestors.iter().copied().rev()) {
            let resolved_node_id = self.resolve_object_id(node_id)?;
            let raw_res = match self.document.objects.get(&resolved_node_id) {
                Some(Object::Dictionary(dict)) => dict.get(b"Resources").ok().cloned(),
                _ => None,
            };
            if let Some(raw_res) = raw_res {
                match self.try_resolve_object(raw_res)? {
                    Some(Object::Null) => continue,
                    Some(Object::Dictionary(dict)) => {
                        current_resources = Some(dict);
                        break;
                    }
                    _ => return Ok(()),
                }
            }
        }
        let Some(mut resources) = current_resources else {
            return Ok(());
        };

        let mut components = resource_path.split(|&c| c == b'/').peekable();
        for _ in 0..=crate::scan_cleanup_pdf::viewer::MAX_FORM_DEPTH {
            let scope_cs = match resources.get(b"ColorSpace").cloned() {
                Ok(raw_cs) => match self.try_resolve_object(raw_cs)? {
                    Some(Object::Dictionary(cs_dict)) => {
                        self.load_dict_keys_shallow(
                            &cs_dict,
                            &[b"DefaultGray", b"DefaultRGB", b"DefaultCMYK"],
                        )?;
                        Some(cs_dict)
                    }
                    _ => None,
                },
                Err(_) => None,
            };

            let Some(name) = components.next() else {
                return Ok(());
            };
            if name.is_empty() {
                return Ok(());
            }
            let Ok(xobjects_raw) = resources.get(b"XObject").cloned() else {
                return Ok(());
            };
            let Some(Object::Dictionary(xobjects)) = self.try_resolve_object(xobjects_raw)? else {
                return Ok(());
            };
            let Ok(entry) = xobjects.get(name).cloned() else {
                return Ok(());
            };
            let Some(Object::Stream(stream)) = self.try_resolve_object(entry)? else {
                return Ok(());
            };
            let subtype = match stream.dict.get(b"Subtype").cloned() {
                Ok(raw) => match self.try_resolve_object(raw)? {
                    Some(Object::Name(n)) => Some(n),
                    _ => None,
                },
                Err(_) => None,
            };

            if components.peek().is_some() {
                if subtype.as_deref() != Some(b"Form") {
                    return Ok(());
                }
                let Ok(child_res) = stream.dict.get(b"Resources").cloned() else {
                    return Ok(());
                };
                match self.try_resolve_object(child_res)? {
                    Some(Object::Dictionary(dict)) => resources = dict,
                    _ => return Ok(()),
                }
            } else {
                self.load_viewer_target_image_dict(&stream.dict, scope_cs.as_ref(), true)?;
                return Ok(());
            }
        }
        Ok(())
    }

    fn load_viewer_color_space_for_image(
        &mut self,
        raw: &Object,
        scope_cs: Option<&Dictionary>,
        depth: u8,
        allow_indexed: bool,
    ) -> Result<()> {
        if depth > 2 {
            return Ok(());
        }
        self.load_value_shallow_refs(raw)?;
        let Some(resolved) = self.try_resolve_object(raw.clone())? else {
            return Ok(());
        };
        match resolved {
            Object::Name(name) if depth < 2 => {
                if !matches!(
                    name.as_slice(),
                    b"DeviceGray" | b"DeviceRGB" | b"DeviceCMYK"
                ) {
                    if let Some(named_cs) = scope_cs.and_then(|cs| cs.get(&name).ok()).cloned() {
                        self.load_viewer_color_space_for_image(
                            &named_cs,
                            scope_cs,
                            depth + 1,
                            allow_indexed,
                        )?;
                    }
                }
            }
            Object::Array(values) if allow_indexed && values.len() == 4 => {
                let is_indexed = self
                    .try_resolve_object(values[0].clone())?
                    .is_some_and(|o| matches!(o, Object::Name(n) if n == b"Indexed" || n == b"I"));
                if is_indexed {
                    self.load_viewer_color_space_for_image(&values[1], scope_cs, 1, false)?;
                    if let Some(Object::Stream(lookup_stream)) =
                        self.try_resolve_object(values[3].clone())?
                    {
                        self.load_stream_filters_for_scan_cleanup(&lookup_stream.dict)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn load_viewer_target_image_dict(
        &mut self,
        dict: &Dictionary,
        scope_cs: Option<&Dictionary>,
        follow_smask: bool,
    ) -> Result<()> {
        self.load_image_dict_for_scan_cleanup(dict, false)?;
        self.load_dict_keys_shallow(dict, &[b"Mask", b"Alternates", b"OPI", b"SMask"])?;
        if let Some(raw_cs) = dict
            .get(b"ColorSpace")
            .ok()
            .or_else(|| dict.get(b"CS").ok())
            .cloned()
        {
            self.load_viewer_color_space_for_image(&raw_cs, scope_cs, 0, true)?;
        }
        if follow_smask {
            if let Ok(raw_smask) = dict.get(b"SMask").cloned() {
                if let Some(Object::Stream(mask_stream)) = self.try_resolve_object(raw_smask)? {
                    self.load_viewer_target_image_dict(&mask_stream.dict, None, false)?;
                }
            }
        }
        Ok(())
    }

    fn load_viewer_page_fonts(
        &mut self,
        resolved_page_id: ObjectId,
        ancestors: &[ObjectId],
    ) -> Result<()> {
        let mut resource_objs = Vec::new();
        let mut seen_nodes = HashSet::new();
        let mut current = Some(resolved_page_id);
        while let Some(id) = current {
            if !seen_nodes.insert(id) {
                break;
            }
            let resolved_id = self.resolve_object_id(id)?;
            if resolved_id != id && !seen_nodes.insert(resolved_id) {
                break;
            }
            if let Some(Object::Dictionary(dict)) = self.document.objects.get(&resolved_id) {
                if let Ok(resources) = dict.get(b"Resources").cloned() {
                    resource_objs.push(resources);
                }
                current = dict
                    .get(b"Parent")
                    .ok()
                    .and_then(|value| value.as_reference().ok());
            } else {
                break;
            }
        }

        // If any top-down ancestor was not reached via `/Parent` (for example a
        // page omitting `/Parent`), load both its scan-cleanup resources and
        // fonts too.
        let mut extra_ancestor_resources = Vec::new();
        for &ancestor_id in ancestors.iter().rev() {
            let resolved_ancestor_id = self.resolve_object_id(ancestor_id)?;
            if !seen_nodes.insert(resolved_ancestor_id) {
                continue;
            }
            if let Some(Object::Dictionary(dict)) = self.document.objects.get(&resolved_ancestor_id)
            {
                if let Ok(resources) = dict.get(b"Resources").cloned() {
                    extra_ancestor_resources.push(resources.clone());
                    resource_objs.push(resources);
                }
            }
        }
        if !extra_ancestor_resources.is_empty() {
            let mut visited_scan_forms = HashSet::new();
            for resources in extra_ancestor_resources {
                self.load_resources_for_scan_cleanup(resources, &mut visited_scan_forms, 0)?;
            }
        }

        let mut visited_resources = HashSet::new();
        let mut visited_forms = HashSet::new();
        let mut visited_fonts = HashSet::new();
        let mut visited_descriptors = HashSet::new();
        for resources in resource_objs {
            self.load_resources_fonts_for_viewer(
                resources,
                &mut visited_resources,
                &mut visited_forms,
                &mut visited_fonts,
                &mut visited_descriptors,
                0,
            )?;
        }
        Ok(())
    }

    fn load_resources_fonts_for_viewer(
        &mut self,
        resources_obj: Object,
        visited_resources: &mut HashSet<ObjectId>,
        visited_forms: &mut HashSet<ObjectId>,
        visited_fonts: &mut HashSet<ObjectId>,
        visited_descriptors: &mut HashSet<ObjectId>,
        depth: usize,
    ) -> Result<()> {
        if depth > MAX_VIEWER_RESOURCE_FORM_DEPTH {
            return Ok(());
        }
        if let Some(res_id) = self.try_resolve_ref_id(&resources_obj)? {
            if !visited_resources.insert(res_id) {
                return Ok(());
            }
        }
        let Some(Object::Dictionary(resources)) = self.try_resolve_object(resources_obj)? else {
            return Ok(());
        };
        if let Ok(fonts_obj) = resources.get(b"Font").cloned() {
            if let Some(Object::Dictionary(fonts)) = self.try_resolve_object(fonts_obj)? {
                for (_, font_entry) in fonts {
                    self.load_font_dict_for_viewer(
                        font_entry,
                        visited_fonts,
                        visited_descriptors,
                        true,
                        0,
                    )?;
                }
            }
        }
        if let Ok(ext_g_state_obj) = resources.get(b"ExtGState").cloned() {
            if let Some(Object::Dictionary(states)) = self.try_resolve_object(ext_g_state_obj)? {
                for (_, entry) in states {
                    let Some(Object::Dictionary(state_dict)) = self.try_resolve_object(entry)?
                    else {
                        continue;
                    };
                    if let Ok(smask) = state_dict.get(b"SMask").cloned() {
                        if let Some(Object::Dictionary(smask_dict)) =
                            self.try_resolve_object(smask)?
                        {
                            if let Ok(g_obj) = smask_dict.get(b"G").cloned() {
                                let form_id = self.try_resolve_ref_id(&g_obj)?;
                                if let Some(Object::Stream(stream)) =
                                    self.try_resolve_object(g_obj)?
                                {
                                    let should_recurse = match form_id {
                                        Some(id) => visited_forms.insert(id),
                                        None => true,
                                    };
                                    if should_recurse {
                                        if let Ok(child_res) =
                                            stream.dict.get(b"Resources").cloned()
                                        {
                                            self.load_resources_fonts_for_viewer(
                                                child_res,
                                                visited_resources,
                                                visited_forms,
                                                visited_fonts,
                                                visited_descriptors,
                                                depth + 1,
                                            )?;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Ok(xobjects_obj) = resources.get(b"XObject").cloned() {
            if let Some(Object::Dictionary(xobjects)) = self.try_resolve_object(xobjects_obj)? {
                for (_, entry) in xobjects {
                    let form_id = self.try_resolve_ref_id(&entry)?;
                    let Some(Object::Stream(stream)) = self.try_resolve_object(entry)? else {
                        continue;
                    };
                    let is_form = match stream.dict.get(b"Subtype").cloned() {
                        Ok(raw) => matches!(
                            self.try_resolve_object(raw)?,
                            Some(Object::Name(name)) if name == b"Form"
                        ),
                        Err(_) => false,
                    };
                    if !is_form {
                        continue;
                    }
                    if let Some(id) = form_id {
                        if !visited_forms.insert(id) {
                            continue;
                        }
                    }
                    if let Ok(child_res) = stream.dict.get(b"Resources").cloned() {
                        self.load_resources_fonts_for_viewer(
                            child_res,
                            visited_resources,
                            visited_forms,
                            visited_fonts,
                            visited_descriptors,
                            depth + 1,
                        )?;
                    }
                }
            }
        }
        Ok(())
    }

    fn load_cmap_stream_skeleton(
        &mut self,
        dict: &Dictionary,
        visited_cmaps: &mut HashSet<ObjectId>,
        depth: usize,
    ) -> Result<()> {
        if depth > MAX_VIEWER_CMAP_DEPTH {
            return Ok(());
        }
        self.load_dict_keys_shallow(dict, &[b"Type", b"CMapName", b"WMode"])?;
        self.load_stream_filters_for_scan_cleanup(dict)?;
        if let Ok(cid_info_obj) = dict.get(b"CIDSystemInfo").cloned() {
            if let Some(Object::Dictionary(info)) = self.try_resolve_object(cid_info_obj)? {
                self.load_dict_keys_shallow(&info, &[b"Registry", b"Ordering", b"Supplement"])?;
            }
        }
        if let Ok(use_cmap_obj) = dict.get(b"UseCMap").cloned() {
            let cmap_id = self.try_resolve_ref_id(&use_cmap_obj)?;
            let should_recurse = match cmap_id {
                Some(id) => visited_cmaps.insert(id),
                None => true,
            };
            if should_recurse {
                if let Some(Object::Stream(parent_cmap)) = self.try_resolve_object(use_cmap_obj)? {
                    self.load_cmap_stream_skeleton(&parent_cmap.dict, visited_cmaps, depth + 1)?;
                }
            }
        }
        Ok(())
    }

    fn load_font_dict_for_viewer(
        &mut self,
        font_obj: Object,
        visited_fonts: &mut HashSet<ObjectId>,
        visited_descriptors: &mut HashSet<ObjectId>,
        load_font_programs: bool,
        depth: usize,
    ) -> Result<()> {
        if depth > MAX_VIEWER_FONT_DEPTH {
            return Ok(());
        }
        if let Some(font_id) = self.try_resolve_ref_id(&font_obj)? {
            if !visited_fonts.insert(font_id) {
                return Ok(());
            }
        }
        let Some(Object::Dictionary(font_dict)) = self.try_resolve_object(font_obj)? else {
            return Ok(());
        };
        self.load_dict_keys_shallow(&font_dict, FONT_SHALLOW_KEYS)?;

        if let Ok(cid_info_obj) = font_dict.get(b"CIDSystemInfo").cloned() {
            if let Some(Object::Dictionary(info)) = self.try_resolve_object(cid_info_obj)? {
                self.load_dict_keys_shallow(&info, &[b"Registry", b"Ordering", b"Supplement"])?;
            }
        }

        if let Ok(encoding_obj) = font_dict.get(b"Encoding").cloned() {
            match self.try_resolve_object(encoding_obj)? {
                Some(Object::Dictionary(enc)) => {
                    self.load_dict_keys_shallow(&enc, &[b"Type", b"BaseEncoding", b"Differences"])?;
                }
                Some(Object::Stream(cmap_stream)) => {
                    self.load_cmap_stream_skeleton(&cmap_stream.dict, &mut HashSet::new(), 0)?;
                }
                _ => {}
            }
        }

        if let Ok(to_unicode_obj) = font_dict.get(b"ToUnicode").cloned() {
            if let Some(Object::Stream(cmap_stream)) = self.try_resolve_object(to_unicode_obj)? {
                self.load_cmap_stream_skeleton(&cmap_stream.dict, &mut HashSet::new(), 0)?;
            }
        }

        if load_font_programs {
            if let Ok(cid_to_gid_obj) = font_dict.get(b"CIDToGIDMap").cloned() {
                if let Some(Object::Stream(map_stream)) = self.try_resolve_object(cid_to_gid_obj)? {
                    self.load_stream_filters_for_scan_cleanup(&map_stream.dict)?;
                }
            }
        }

        if let Ok(descriptor_obj) = font_dict.get(b"FontDescriptor").cloned() {
            let desc_id = self.try_resolve_ref_id(&descriptor_obj)?;
            let should_load_desc = match desc_id {
                Some(id) => visited_descriptors.insert(id),
                None => true,
            };
            if should_load_desc {
                if let Some(Object::Dictionary(descriptor)) =
                    self.try_resolve_object(descriptor_obj)?
                {
                    self.load_dict_keys_shallow(&descriptor, FONT_DESCRIPTOR_KEYS)?;
                    if load_font_programs {
                        for &font_file_key in FONT_FILE_KEYS {
                            if let Ok(file_obj) = descriptor.get(font_file_key).cloned() {
                                if let Some(Object::Stream(stream)) =
                                    self.try_resolve_object(file_obj)?
                                {
                                    self.load_dict_keys_shallow(&stream.dict, FONT_FILE_META_KEYS)?;
                                    self.load_stream_filters_for_scan_cleanup(&stream.dict)?;
                                }
                            }
                        }
                    }
                }
            }
        }

        if let Ok(descendants_obj) = font_dict.get(b"DescendantFonts").cloned() {
            if let Some(Object::Array(descendants)) = self.try_resolve_object(descendants_obj)? {
                for descendant in descendants {
                    self.load_font_dict_for_viewer(
                        descendant,
                        visited_fonts,
                        visited_descriptors,
                        load_font_programs,
                        depth + 1,
                    )?;
                }
            }
        }

        Ok(())
    }

    /// Sparsely loads page `/Contents`, the winning inherited `/Resources`
    /// text subgraph (skipping embedded font programs, Image `/SMask`/`/Mask`/
    /// `/ColorSpace`/`/ICCBased`, `/Pattern`, `/Shading`, and shadowed ancestor
    /// `/Resources`), and optionally visible annotation appearance metadata.
    fn load_viewer_page_text_objects(
        &mut self,
        resolved_page_id: ObjectId,
        ancestors: &[ObjectId],
        include_annotation_text: bool,
        cached_fonts: Option<&crate::viewer_text::DocumentFontCache>,
    ) -> Result<()> {
        if let Some(raw_contents) = self
            .document
            .objects
            .get(&resolved_page_id)
            .and_then(|obj| obj.as_dict().ok())
            .and_then(|dict| dict.get(b"Contents").ok())
            .cloned()
        {
            let mut visited_nodes = 0usize;
            let mut stream_count = 0usize;
            let mut active = HashSet::new();
            self.load_contents_stream_skeletons(
                raw_contents,
                &mut active,
                &mut visited_nodes,
                &mut stream_count,
                0,
            )?;
        }

        let mut visited_resources = HashSet::new();
        let mut visited_forms = HashSet::new();
        let mut visited_fonts = HashSet::new();
        let mut visited_descriptors = HashSet::new();

        for node_id in std::iter::once(resolved_page_id).chain(ancestors.iter().copied().rev()) {
            let resolved_node_id = self.resolve_object_id(node_id)?;
            let raw_res = match self.document.objects.get(&resolved_node_id) {
                Some(Object::Dictionary(dict)) => dict.get(b"Resources").ok().cloned(),
                _ => None,
            };
            let Some(raw_res) = raw_res else {
                continue;
            };
            match self.try_resolve_object(raw_res.clone())? {
                Some(Object::Null) => continue,
                Some(Object::Dictionary(_)) => {
                    self.load_resources_for_text(
                        raw_res,
                        &mut visited_resources,
                        &mut visited_forms,
                        &mut visited_fonts,
                        &mut visited_descriptors,
                        cached_fonts,
                        0,
                    )?;
                    break;
                }
                _ => break,
            }
        }

        if include_annotation_text {
            self.load_viewer_annotation_text_metadata(
                resolved_page_id,
                ancestors,
                &mut visited_resources,
                &mut visited_forms,
                &mut visited_fonts,
                &mut visited_descriptors,
                cached_fonts,
            )?;
        }
        Ok(())
    }

    /// Sparsely loads visible annotation normal appearance metadata (`/F`, `/Rect`,
    /// `/AS`, active `/AP /N` stream header/bbox/matrix/filters, and its
    /// `/Resources` text subgraph) without reading stream body bytes,
    /// `Hidden`/`NoView` appearances, unselected `/AP /N` states, `/R`/`/D`
    /// appearances, or unrelated pages.
    #[allow(clippy::too_many_arguments)]
    fn load_viewer_annotation_text_metadata(
        &mut self,
        resolved_page_id: ObjectId,
        ancestors: &[ObjectId],
        visited_resources: &mut HashSet<ObjectId>,
        visited_forms: &mut HashSet<ObjectId>,
        visited_fonts: &mut HashSet<ObjectId>,
        visited_descriptors: &mut HashSet<ObjectId>,
        cached_fonts: Option<&crate::viewer_text::DocumentFontCache>,
    ) -> Result<()> {
        let mut annots_obj = None;
        for node_id in std::iter::once(resolved_page_id).chain(ancestors.iter().rev().copied()) {
            let resolved_node = self.resolve_object_id(node_id)?;
            if let Some(Object::Dictionary(dict)) = self.document.objects.get(&resolved_node) {
                if let Ok(raw) = dict.get(b"Annots").cloned() {
                    annots_obj = Some(raw);
                    break;
                }
            }
        }
        let Some(annots_obj) = annots_obj else {
            return Ok(());
        };
        let Some(Object::Array(annots)) = self.try_resolve_object(annots_obj)? else {
            return Ok(());
        };
        if annots.len() > crate::viewer_text::MAX_PAGE_ANNOTATIONS {
            return Ok(());
        }

        let mut loaded_appearances = 0usize;

        for annot_ref in annots {
            let Some(Object::Dictionary(annot_dict)) = self.try_resolve_object(annot_ref)? else {
                continue;
            };
            propagate_native_error(
                self.load_dict_keys_shallow(&annot_dict, &[b"F", b"Rect", b"AS"]),
            )?;

            if !crate::viewer_text::has_visible_rect(&self.document, &annot_dict) {
                continue;
            }

            let Ok(raw_ap) = annot_dict.get(b"AP").cloned() else {
                continue;
            };
            let Some(Object::Dictionary(ap_dict)) = self.try_resolve_object(raw_ap)? else {
                continue;
            };
            let Ok(raw_n) = ap_dict.get(b"N").cloned() else {
                continue;
            };
            let (appearance_stream_id, appearance_stream) = match self
                .try_resolve_object(raw_n.clone())?
            {
                Some(Object::Stream(stream)) => (self.try_resolve_ref_id(&raw_n)?, stream),
                Some(Object::Dictionary(state_dict)) => {
                    let Ok(raw_as) = annot_dict.get(b"AS").cloned() else {
                        continue;
                    };
                    let Some(Object::Name(state_name)) = self.try_resolve_object(raw_as)? else {
                        continue;
                    };
                    let Ok(raw_state) = state_dict.get(&state_name).cloned() else {
                        continue;
                    };
                    let state_id = self.try_resolve_ref_id(&raw_state)?;
                    let Some(Object::Stream(stream)) = self.try_resolve_object(raw_state)? else {
                        continue;
                    };
                    (state_id, stream)
                }
                _ => continue,
            };

            loaded_appearances += 1;
            if loaded_appearances > crate::viewer_text::MAX_ANNOTATION_APPEARANCES {
                break;
            }
            if let Some(id) = appearance_stream_id {
                visited_forms.insert(id);
            }

            propagate_native_error(self.load_dict_keys_shallow(
                &appearance_stream.dict,
                &[b"BBox", b"Matrix", b"Length"],
            ))?;
            propagate_native_error(
                self.load_stream_filters_for_scan_cleanup(&appearance_stream.dict),
            )?;
            if let Ok(res_obj) = appearance_stream.dict.get(b"Resources").cloned() {
                self.load_resources_for_text(
                    res_obj,
                    visited_resources,
                    visited_forms,
                    visited_fonts,
                    visited_descriptors,
                    cached_fonts,
                    0,
                )?;
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn load_resources_for_text(
        &mut self,
        resources_obj: Object,
        visited_resources: &mut HashSet<ObjectId>,
        visited_forms: &mut HashSet<ObjectId>,
        visited_fonts: &mut HashSet<ObjectId>,
        visited_descriptors: &mut HashSet<ObjectId>,
        cached_fonts: Option<&crate::viewer_text::DocumentFontCache>,
        depth: usize,
    ) -> Result<()> {
        if depth > MAX_VIEWER_RESOURCE_FORM_DEPTH {
            return Ok(());
        }
        if let Some(res_id) = self.try_resolve_ref_id(&resources_obj)? {
            if !visited_resources.insert(res_id) {
                return Ok(());
            }
        }
        let Some(Object::Dictionary(resources)) = self.try_resolve_object(resources_obj)? else {
            return Ok(());
        };
        if let Ok(fonts_obj) = resources.get(b"Font").cloned() {
            if let Some(Object::Dictionary(fonts)) = self.try_resolve_object(fonts_obj)? {
                if fonts.len() <= MAX_VIEWER_TEXT_RESOURCE_ENTRIES {
                    for (_, font_entry) in fonts {
                        if let Object::Reference(id) = font_entry {
                            if cached_fonts.is_some_and(|c| c.contains(id)) {
                                continue;
                            }
                        }
                        self.load_font_dict_for_viewer(
                            font_entry,
                            visited_fonts,
                            visited_descriptors,
                            false,
                            0,
                        )?;
                    }
                }
            }
        }
        if let Ok(ext_g_state_obj) = resources.get(b"ExtGState").cloned() {
            if let Some(Object::Dictionary(states)) = self.try_resolve_object(ext_g_state_obj)? {
                if states.len() <= MAX_VIEWER_TEXT_RESOURCE_ENTRIES {
                    for (_, entry) in states {
                        let Some(Object::Dictionary(state_dict)) =
                            self.try_resolve_object(entry)?
                        else {
                            continue;
                        };
                        if let Ok(font_obj) = state_dict.get(b"Font").cloned() {
                            propagate_native_error(
                                self.load_dict_keys_shallow(&state_dict, &[b"Font"]),
                            )?;
                            if let Some(Object::Array(items)) = self.try_resolve_object(font_obj)? {
                                if let Some(font_entry) = items.into_iter().next() {
                                    if let Object::Reference(id) = font_entry {
                                        if cached_fonts.is_some_and(|c| c.contains(id)) {
                                            continue;
                                        }
                                    }
                                    self.load_font_dict_for_viewer(
                                        font_entry,
                                        visited_fonts,
                                        visited_descriptors,
                                        false,
                                        0,
                                    )?;
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Ok(props_obj) = resources.get(b"Properties").cloned() {
            if let Some(Object::Dictionary(props)) = self.try_resolve_object(props_obj)? {
                if props.len() <= MAX_VIEWER_TEXT_RESOURCE_ENTRIES {
                    for (_, entry) in props {
                        if let Some(Object::Dictionary(prop_dict)) =
                            self.try_resolve_object(entry)?
                        {
                            propagate_native_error(
                                self.load_dict_keys_shallow(&prop_dict, &[b"MCID", b"ActualText"]),
                            )?;
                        }
                    }
                }
            }
        }
        if let Ok(xobjects_obj) = resources.get(b"XObject").cloned() {
            if let Some(Object::Dictionary(xobjects)) = self.try_resolve_object(xobjects_obj)? {
                if xobjects.len() <= MAX_VIEWER_TEXT_RESOURCE_ENTRIES {
                    for (_, entry) in xobjects {
                        let form_id = self.try_resolve_ref_id(&entry)?;
                        let Some(Object::Stream(stream)) = self.try_resolve_object(entry)? else {
                            continue;
                        };
                        let is_form = match stream.dict.get(b"Subtype").cloned() {
                            Ok(raw) => matches!(
                                self.try_resolve_object(raw)?,
                                Some(Object::Name(name)) if name == b"Form"
                            ),
                            Err(_) => false,
                        };
                        if !is_form {
                            continue;
                        }
                        if let Some(id) = form_id {
                            if !visited_forms.insert(id) {
                                continue;
                            }
                        }
                        propagate_native_error(self.load_dict_keys_shallow(
                            &stream.dict,
                            &[b"BBox", b"Matrix", b"Length"],
                        ))?;
                        propagate_native_error(
                            self.load_stream_filters_for_scan_cleanup(&stream.dict),
                        )?;
                        if let Ok(child_res) = stream.dict.get(b"Resources").cloned() {
                            self.load_resources_for_text(
                                child_res,
                                visited_resources,
                                visited_forms,
                                visited_fonts,
                                visited_descriptors,
                                cached_fonts,
                                depth + 1,
                            )?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Sparsely loads only the metadata needed to run bounded link-caption text
    /// intersection on `resolved_page_id`: inherited page geometry boxes,
    /// `/Contents` stream skeletons (filters + `/Length`, never stream bytes),
    /// and the effective `/Resources` text subgraph (fonts, Form XObjects,
    /// `ExtGState /Font`, `Properties`). Never loads `/AP`, `/EF`, unrelated
    /// image stream payloads, or other pages.
    fn load_viewer_page_link_text_metadata(
        &mut self,
        resolved_page_id: ObjectId,
        ancestors: &[ObjectId],
    ) -> Result<()> {
        for branch_id in ancestors
            .iter()
            .copied()
            .chain(std::iter::once(resolved_page_id))
        {
            let resolved_branch_id = self.resolve_object_id(branch_id)?;
            self.load_direct_keys(resolved_branch_id, PAGE_GEOMETRY_INHERITED_KEYS)?;
        }

        self.load_viewer_page_text_objects(resolved_page_id, ancestors, false, None)
    }

    fn load_contents_stream_skeletons(
        &mut self,
        raw: Object,
        active: &mut HashSet<ObjectId>,
        visited_nodes: &mut usize,
        stream_count: &mut usize,
        depth: usize,
    ) -> Result<()> {
        const MAX_CONTENTS_NESTING: usize = 4;
        const MAX_CONTENTS_STREAMS: usize = 1_024;
        const MAX_CONTENTS_NODES: usize = 4_096;

        if depth > MAX_CONTENTS_NESTING {
            return Ok(());
        }
        *visited_nodes = visited_nodes.saturating_add(1);
        if *visited_nodes > MAX_CONTENTS_NODES {
            return Ok(());
        }
        let ref_id = self.try_resolve_ref_id(&raw)?;
        if let Some(id) = ref_id {
            if !active.insert(id) {
                return Ok(());
            }
        }
        let result = match self.try_resolve_object(raw)? {
            Some(Object::Stream(stream)) => {
                *stream_count = stream_count.saturating_add(1);
                if *stream_count <= MAX_CONTENTS_STREAMS {
                    propagate_native_error(
                        self.load_dict_keys_shallow(&stream.dict, &[b"Length"]),
                    )?;
                    propagate_native_error(
                        self.load_stream_filters_for_scan_cleanup(&stream.dict),
                    )?;
                }
                Ok(())
            }
            Some(Object::Array(children)) => {
                for child in children {
                    if *stream_count >= MAX_CONTENTS_STREAMS || *visited_nodes >= MAX_CONTENTS_NODES
                    {
                        break;
                    }
                    self.load_contents_stream_skeletons(
                        child,
                        active,
                        visited_nodes,
                        stream_count,
                        depth + 1,
                    )?;
                }
                Ok(())
            }
            _ => Ok(()),
        };
        if let Some(id) = ref_id {
            active.remove(&id);
        }
        result
    }
}

#[cfg(test)]
mod viewer_source {
    use super::*;
    use lopdf::{dictionary, Stream};
    use std::cell::RefCell;

    /// Recording byte source that logs every range read without copying the
    /// underlying PDF buffer.
    struct RecordingSource<'a> {
        bytes: &'a [u8],
        reads: RefCell<Vec<(u64, u64)>>,
    }

    impl<'a> RecordingSource<'a> {
        fn new(bytes: &'a [u8]) -> Self {
            Self {
                bytes,
                reads: RefCell::new(Vec::new()),
            }
        }

        fn total_bytes_read(&self) -> u64 {
            self.reads.borrow().iter().map(|(_, len)| *len).sum()
        }

        fn read_count(&self) -> usize {
            self.reads.borrow().len()
        }

        fn overlaps(&self, start: u64, end: u64) -> bool {
            assert!(start < end);
            self.reads.borrow().iter().any(|&(r_start, r_len)| {
                let r_end = r_start.saturating_add(r_len);
                r_start < end && start < r_end
            })
        }
    }

    impl ByteSource for RecordingSource<'_> {
        fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
            self.reads.borrow_mut().push((offset, buffer.len() as u64));
            self.bytes.read_at(offset, buffer)
        }

        fn copy_range(&self, offset: u64, len: u64, output: &mut impl Write) -> io::Result<()> {
            self.reads.borrow_mut().push((offset, len));
            self.bytes.copy_range(offset, len, output)
        }
    }

    fn save_pdf(doc: &mut Document) -> Vec<u8> {
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    }

    fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack
            .windows(needle.len())
            .position(|window| window == needle)
    }

    fn build_flat_pdf_with_padding(
        page_count: usize,
        content_padding_bytes: usize,
    ) -> (Vec<u8>, Vec<ObjectId>, Vec<ObjectId>) {
        let mut doc = Document::with_version("1.7");
        let root_pages_id = doc.new_object_id();
        let mut kids = Vec::with_capacity(page_count);
        let mut page_ids = Vec::with_capacity(page_count);
        let mut content_ids = Vec::with_capacity(page_count);

        for index in 0..page_count {
            let mut payload =
                format!("q 0 0 100 100 re f Q % PAGE_MARKER_{index:04}_").into_bytes();
            if payload.len() < content_padding_bytes {
                payload.resize(content_padding_bytes, b' ');
            }
            let content_id = doc.add_object(Stream::new(Dictionary::new(), payload));
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => root_pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Contents" => content_id,
                "Resources" => dictionary! {},
            });
            kids.push(Object::Reference(page_id));
            page_ids.push(page_id);
            content_ids.push(content_id);
        }

        doc.set_object(
            root_pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => kids,
                "Count" => page_count as i64,
            },
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => root_pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        (save_pdf(&mut doc), page_ids, content_ids)
    }

    fn build_nested_pdf(
        branches: usize,
        pages_per_branch: usize,
        indirect_branch_kids: bool,
    ) -> (Vec<u8>, Vec<ObjectId>, Vec<ObjectId>, Vec<ObjectId>) {
        let mut doc = Document::with_version("1.7");
        let root_pages_id = doc.new_object_id();
        let mut root_kids = Vec::with_capacity(branches + 1);
        let mut branch_ids = Vec::with_capacity(branches);
        let mut branch_kids_ids = Vec::new();
        let mut page_ids = Vec::with_capacity(branches * pages_per_branch);

        // Insert one legitimate empty `/Pages` node (`/Count 0`) in the middle
        // to verify empty subtrees do not confuse prefix counting.
        let empty_branch_id = doc.add_object(dictionary! {
            "Type" => "Pages",
            "Parent" => root_pages_id,
            "Kids" => Vec::<Object>::new(),
            "Count" => 0,
        });

        for branch in 0..branches {
            if branch == branches / 2 {
                root_kids.push(Object::Reference(empty_branch_id));
            }
            let branch_id = doc.new_object_id();
            let mut kids = Vec::with_capacity(pages_per_branch);
            for slot in 0..pages_per_branch {
                let page_num = branch * pages_per_branch + slot + 1;
                let content_id = doc.add_object(Stream::new(
                    Dictionary::new(),
                    format!("q 10 10 50 50 re f Q % p{page_num}").into_bytes(),
                ));
                let page_id = doc.add_object(dictionary! {
                    "Type" => "Page",
                    "Parent" => branch_id,
                    "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                    "Contents" => content_id,
                    "Resources" => dictionary! {},
                });
                kids.push(Object::Reference(page_id));
                page_ids.push(page_id);
            }
            let kids_entry: Object = if indirect_branch_kids {
                let kids_id = doc.add_object(Object::Array(kids));
                branch_kids_ids.push(kids_id);
                Object::Reference(kids_id)
            } else {
                Object::Array(kids)
            };
            doc.set_object(
                branch_id,
                dictionary! {
                    "Type" => "Pages",
                    "Parent" => root_pages_id,
                    "Kids" => kids_entry,
                    "Count" => pages_per_branch as i64,
                },
            );
            branch_ids.push(branch_id);
            root_kids.push(Object::Reference(branch_id));
        }

        doc.set_object(
            root_pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => root_kids,
                "Count" => (branches * pages_per_branch) as i64,
            },
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => root_pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        (save_pdf(&mut doc), branch_ids, branch_kids_ids, page_ids)
    }

    #[test]
    fn sparse_flat_tree_visits_only_requested_page_and_matches_resolver() {
        let (bytes, page_ids, content_ids) = build_flat_pdf_with_padding(300, 8 * 1024);
        let len = bytes.len() as u64;

        let eager = SourcePdf::open(&bytes[..], len).unwrap();
        let eager_resolver = PageTreeResolver::new(&eager.document).unwrap();
        let expected_id = eager_resolver.page_id(&eager.document, 150).unwrap();
        assert_eq!(expected_id, page_ids[149]);

        let mut session = ScanCleanupSourceSession::open(&bytes[..], len).unwrap();
        let session_pages = session.ensure_pages_loaded(&[150]).unwrap();
        assert_eq!(session_pages[0].1, expected_id);

        let recording = RecordingSource::new(&bytes);
        let (sparse, page_id) = load_viewer_page_source(&recording, len, 150).unwrap();
        assert_eq!(page_id, expected_id);

        // Only catalog, root /Pages, target page, and target content skeleton
        // should be present in the sparse document.
        assert!(sparse.document.objects.contains_key(&page_ids[149]));
        assert!(sparse.document.objects.contains_key(&content_ids[149]));
        assert!(!sparse.document.objects.contains_key(&page_ids[0]));
        assert!(!sparse.document.objects.contains_key(&page_ids[148]));
        assert!(!sparse.document.objects.contains_key(&page_ids[150]));
        assert!(!sparse.document.objects.contains_key(&page_ids[299]));
        assert!(
            sparse.document.objects.len() <= 8,
            "expected <= 8 loaded objects on flat tree, got {}",
            sparse.document.objects.len()
        );

        // Distant pages' content bodies and object headers were never touched.
        let distant_early = find_subslice(&bytes, b"PAGE_MARKER_0010_").unwrap() as u64;
        let distant_late = find_subslice(&bytes, b"PAGE_MARKER_0280_").unwrap() as u64;
        assert!(!recording.overlaps(distant_early, distant_early + 4096));
        assert!(!recording.overlaps(distant_late, distant_late + 4096));

        // Target /Contents is a stream skeleton whose body stays empty until
        // read on demand via `raw_stream`.
        let content_stream = sparse
            .document
            .get_object(content_ids[149])
            .unwrap()
            .as_stream()
            .unwrap();
        assert!(content_stream.content.is_empty());
        let raw = sparse.raw_stream(content_ids[149], 64 * 1024).unwrap();
        assert!(raw.starts_with(b"q 0 0 100 100 re f Q % PAGE_MARKER_0149_"));
    }

    #[test]
    fn sparse_nested_tree_count_aware_prefix_skips_unvisited_subtrees() {
        let (bytes, branch_ids, branch_kids_ids, page_ids) = build_nested_pdf(20, 50, true);
        let len = bytes.len() as u64;

        let eager = SourcePdf::open(&bytes[..], len).unwrap();
        let eager_resolver = PageTreeResolver::new(&eager.document).unwrap();

        for page_number in [1_u32, 50, 51, 500, 501, 523, 1000] {
            let expected_id = eager_resolver
                .page_id(&eager.document, page_number)
                .unwrap();
            let (_sparse, actual_id) =
                load_viewer_page_source(&bytes[..], len, page_number).unwrap();
            assert_eq!(actual_id, expected_id, "mismatch on page {page_number}");
            assert_eq!(actual_id, page_ids[(page_number - 1) as usize]);
        }

        // Inspect exact sparsity for page 523 (branch index 10, leaf index 22).
        let (sparse, page_id) = load_viewer_page_source(&bytes[..], len, 523).unwrap();
        assert_eq!(page_id, page_ids[522]);

        // Preceding branches (0..10) loaded only their `/Pages` dicts to read
        // `/Count`; their indirect `/Kids` arrays and leaf pages stayed unread.
        for prior_branch in 0..10 {
            assert!(sparse
                .document
                .objects
                .contains_key(&branch_ids[prior_branch]));
            assert!(
                !sparse
                    .document
                    .objects
                    .contains_key(&branch_kids_ids[prior_branch]),
                "prior branch {prior_branch} /Kids array should not be loaded"
            );
            assert!(!sparse
                .document
                .objects
                .contains_key(&page_ids[prior_branch * 50]));
        }

        // Following branches (11..20) were not visited at all.
        for later_branch in 11..20 {
            assert!(
                !sparse
                    .document
                    .objects
                    .contains_key(&branch_ids[later_branch]),
                "later branch {later_branch} should not be loaded"
            );
            assert!(!sparse
                .document
                .objects
                .contains_key(&branch_kids_ids[later_branch]));
            assert!(!sparse
                .document
                .objects
                .contains_key(&page_ids[later_branch * 50]));
        }

        // Inside the selected flat branch (branch 10), direct indexing loaded
        // only leaf 22 (page 523) and skipped its 49 sibling leaves.
        assert!(sparse.document.objects.contains_key(&page_ids[522]));
        assert!(!sparse.document.objects.contains_key(&page_ids[500]));
        assert!(!sparse.document.objects.contains_key(&page_ids[521]));
        assert!(!sparse.document.objects.contains_key(&page_ids[523]));
        assert!(!sparse.document.objects.contains_key(&page_ids[549]));
        assert!(
            sparse.document.objects.len() <= 20,
            "expected <= 20 objects for nested page 523, got {}",
            sparse.document.objects.len()
        );
    }

    #[test]
    fn indirect_kids_indirect_count_and_node_aliases_match_resolver() {
        let mut doc = Document::with_version("1.7");
        let root_pages_id = doc.new_object_id();

        // Branch 1: single-page `/Pages` wrapper behind an alias, tested under
        // parent where `declared_count == kids.len()`.
        let single_wrap_id = doc.new_object_id();
        let p1_real = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => single_wrap_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 300.into()],
            "Resources" => dictionary! {},
        });
        let p1_alias = doc.add_object(Object::Reference(p1_real));
        let single_kids_arr = doc.add_object(Object::Array(vec![Object::Reference(p1_alias)]));
        let single_kids_alias = doc.add_object(Object::Reference(single_kids_arr));
        let single_count_val = doc.add_object(Object::Integer(1));
        let single_count_alias = doc.add_object(Object::Reference(single_count_val));
        doc.set_object(
            single_wrap_id,
            dictionary! {
                "Type" => "Pages",
                "Parent" => root_pages_id,
                "Kids" => single_kids_alias,
                "Count" => single_count_alias,
            },
        );
        let single_wrap_alias = doc.add_object(Object::Reference(single_wrap_id));

        // Branch 2: 2 pages inside a sub-branch whose parent node has
        // `declared_count == kids.len() == 2` via `[sub_2_pages, empty_0_pages]`
        // forcing the direct-index -> prefix-walk fallback.
        let sub_two_parent_id = doc.new_object_id();
        let sub_two_id = doc.new_object_id();
        let p2 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => sub_two_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 300.into()],
            "Resources" => dictionary! {},
        });
        let p3 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => sub_two_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 300.into()],
            "Resources" => dictionary! {},
        });
        doc.set_object(
            sub_two_id,
            dictionary! {
                "Type" => "Pages",
                "Parent" => sub_two_parent_id,
                "Kids" => vec![Object::Reference(p2), Object::Reference(p3)],
                "Count" => 2,
            },
        );
        let empty_zero_id = doc.add_object(dictionary! {
            "Type" => "Pages",
            "Parent" => sub_two_parent_id,
            "Kids" => Vec::<Object>::new(),
            "Count" => 0,
        });
        let sub_two_parent_kids = doc.add_object(Object::Array(vec![
            Object::Reference(sub_two_id),
            Object::Reference(empty_zero_id),
        ]));
        let sub_two_parent_count = doc.add_object(Object::Integer(2));
        doc.set_object(
            sub_two_parent_id,
            dictionary! {
                "Type" => "Pages",
                "Parent" => root_pages_id,
                "Kids" => sub_two_parent_kids,
                "Count" => sub_two_parent_count,
            },
        );

        let root_kids = doc.add_object(Object::Array(vec![
            Object::Reference(single_wrap_alias),
            Object::Reference(sub_two_parent_id),
        ]));
        let root_count = doc.add_object(Object::Integer(3));
        doc.set_object(
            root_pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => root_kids,
                "Count" => root_count,
            },
        );
        let root_pages_alias = doc.add_object(Object::Reference(root_pages_id));
        let catalog_real = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => root_pages_alias,
        });
        let catalog_alias = doc.add_object(Object::Reference(catalog_real));
        doc.trailer.set("Root", catalog_alias);

        let bytes = save_pdf(&mut doc);
        let len = bytes.len() as u64;
        let eager = SourcePdf::open(&bytes[..], len).unwrap();
        let eager_resolver = PageTreeResolver::new(&eager.document).unwrap();

        for page_number in 1..=3 {
            let expected = eager_resolver
                .page_id(&eager.document, page_number)
                .unwrap();
            let (sparse, actual) = load_viewer_page_source(&bytes[..], len, page_number).unwrap();
            assert_eq!(actual, expected, "page {page_number} id mismatch");
            // Aliased leaf dictionary must resolve through `Document::get_dictionary`.
            let dict = sparse.document.get_dictionary(actual).unwrap();
            assert_eq!(dict.get(b"Type").unwrap().as_name().unwrap(), b"Page");
        }
        assert_eq!(
            load_viewer_page_source(&bytes[..], len, 1).unwrap().1,
            p1_alias
        );
    }

    #[test]
    fn wrong_counts_cycles_depth_and_bounds_fail_closed() {
        // 1. Out-of-bounds page numbers (0 and N+1) and empty tree.
        let (flat_bytes, _, _) = build_flat_pdf_with_padding(3, 64);
        assert!(load_viewer_page_source(&flat_bytes[..], flat_bytes.len() as u64, 0).is_err());
        assert!(load_viewer_page_source(&flat_bytes[..], flat_bytes.len() as u64, 4).is_err());

        {
            let mut doc = Document::with_version("1.7");
            let root = doc.add_object(dictionary! {
                "Type" => "Pages",
                "Kids" => Vec::<Object>::new(),
                "Count" => 0,
            });
            let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
            doc.trailer.set("Root", cat);
            let bytes = save_pdf(&mut doc);
            assert!(load_viewer_page_source(&bytes[..], bytes.len() as u64, 1).is_err());
        }

        // 2. Wrong count: child `/Count` exceeds parent `/Count` (root=2, A=5, B=1).
        {
            let mut doc = Document::with_version("1.7");
            let root = doc.new_object_id();
            let p1 = doc.add_object(dictionary! { "Type" => "Page", "Parent" => root });
            let p2 = doc.add_object(dictionary! { "Type" => "Page", "Parent" => root });
            let a = doc.add_object(dictionary! {
                "Type" => "Pages",
                "Parent" => root,
                "Kids" => vec![Object::Reference(p1)],
                "Count" => 5,
            });
            let b = doc.add_object(dictionary! {
                "Type" => "Pages",
                "Parent" => root,
                "Kids" => vec![Object::Reference(p2)],
                "Count" => 1,
            });
            doc.set_object(
                root,
                dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![Object::Reference(a), Object::Reference(b)],
                    "Count" => 2,
                },
            );
            let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
            doc.trailer.set("Root", cat);
            let bytes = save_pdf(&mut doc);
            assert!(load_viewer_page_source(&bytes[..], bytes.len() as u64, 1).is_err());
        }

        // 3. Wrong count: sum of all kids is less than declared `/Count` (root=5, A=2, B=2).
        {
            let mut doc = Document::with_version("1.7");
            let root = doc.new_object_id();
            let make_branch = |doc: &mut Document| {
                let b = doc.new_object_id();
                let p1 = doc.add_object(dictionary! { "Type" => "Page", "Parent" => b });
                let p2 = doc.add_object(dictionary! { "Type" => "Page", "Parent" => b });
                doc.set_object(
                    b,
                    dictionary! {
                        "Type" => "Pages",
                        "Parent" => root,
                        "Kids" => vec![Object::Reference(p1), Object::Reference(p2)],
                        "Count" => 2,
                    },
                );
                b
            };
            let a = make_branch(&mut doc);
            let b = make_branch(&mut doc);
            doc.set_object(
                root,
                dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![Object::Reference(a), Object::Reference(b)],
                    "Count" => 5,
                },
            );
            let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
            doc.trailer.set("Root", cat);
            let bytes = save_pdf(&mut doc);
            assert!(load_viewer_page_source(&bytes[..], bytes.len() as u64, 4).is_err());
            assert!(load_viewer_page_source(&bytes[..], bytes.len() as u64, 5).is_err());
        }

        // 4. Wrong count: sum of children exceeds parent `/Count` (root=5, A=3, B=3).
        {
            let mut doc = Document::with_version("1.7");
            let root = doc.new_object_id();
            let make_branch = |doc: &mut Document| {
                let b = doc.new_object_id();
                let kids: Vec<Object> = (0..3)
                    .map(|_| {
                        Object::Reference(
                            doc.add_object(dictionary! { "Type" => "Page", "Parent" => b }),
                        )
                    })
                    .collect();
                doc.set_object(
                    b,
                    dictionary! {
                        "Type" => "Pages",
                        "Parent" => root,
                        "Kids" => kids,
                        "Count" => 3,
                    },
                );
                b
            };
            let a = make_branch(&mut doc);
            let b = make_branch(&mut doc);
            doc.set_object(
                root,
                dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![Object::Reference(a), Object::Reference(b)],
                    "Count" => 5,
                },
            );
            let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
            doc.trailer.set("Root", cat);
            let bytes = save_pdf(&mut doc);
            assert!(load_viewer_page_source(&bytes[..], bytes.len() as u64, 4).is_err());
        }

        // 5. Direct cycle (`root -> root` under count == 1) and alias cycle (`root -> alias -> root`).
        for via_alias in [false, true] {
            let mut doc = Document::with_version("1.7");
            let root = doc.new_object_id();
            let kid = if via_alias {
                doc.add_object(Object::Reference(root))
            } else {
                root
            };
            doc.set_object(
                root,
                dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![Object::Reference(kid)],
                    "Count" => 1,
                },
            );
            let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
            doc.trailer.set("Root", cat);
            let bytes = save_pdf(&mut doc);
            let err = load_viewer_page_source(&bytes[..], bytes.len() as u64, 1)
                .err()
                .expect("cycle must fail closed");
            assert!(
                err.to_string().contains("cycle"),
                "expected cycle error, got: {err}"
            );
        }

        // 6. Prefix-walk sibling cycle (`root -> [root, p1]` with `/Count 2`).
        {
            let mut doc = Document::with_version("1.7");
            let root = doc.new_object_id();
            let p1 = doc.add_object(dictionary! { "Type" => "Page", "Parent" => root });
            doc.set_object(
                root,
                dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![Object::Reference(root), Object::Reference(p1)],
                    "Count" => 2,
                },
            );
            let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
            doc.trailer.set("Root", cat);
            let bytes = save_pdf(&mut doc);
            assert!(load_viewer_page_source(&bytes[..], bytes.len() as u64, 1).is_err());
        }

        // 7. Structural depth exceeding `PAGE_TREE_DEPTH_LIMIT` (256).
        {
            let mut doc = Document::with_version("1.7");
            let mut child_id = doc.add_object(dictionary! { "Type" => "Page" });
            for _ in 0..(PAGE_TREE_DEPTH_LIMIT + 4) {
                child_id = doc.add_object(dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![Object::Reference(child_id)],
                    "Count" => 1,
                });
            }
            let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => child_id });
            doc.trailer.set("Root", cat);
            let bytes = save_pdf(&mut doc);
            let err = load_viewer_page_source(&bytes[..], bytes.len() as u64, 1)
                .err()
                .expect("excessive depth must fail closed");
            assert!(
                err.to_string().contains("depth"),
                "expected depth error, got: {err}"
            );
        }

        // 8. Non-reference direct dict inside `/Kids` fails closed.
        {
            let mut doc = Document::with_version("1.7");
            let root = doc.add_object(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Dictionary(dictionary! { "Type" => "Page" })],
                "Count" => 1,
            });
            let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
            doc.trailer.set("Root", cat);
            let bytes = save_pdf(&mut doc);
            assert!(load_viewer_page_source(&bytes[..], bytes.len() as u64, 1).is_err());
        }
    }

    #[test]
    fn encrypted_pdf_is_refused_with_encrypted_error() {
        let mut doc = Document::with_version("1.7");
        let root_pages = doc.new_object_id();
        let page = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
        });
        doc.set_object(
            root_pages,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page)],
                "Count" => 1,
            },
        );
        let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root_pages });
        let encrypt = doc.add_object(dictionary! {
            "Filter" => "Standard",
            "V" => 1,
            "R" => 2,
            "P" => -4,
            "O" => Object::string_literal("01234567890123456789012345678901"),
            "U" => Object::string_literal("01234567890123456789012345678901"),
        });
        doc.trailer.set("Root", cat);
        doc.trailer.set("Encrypt", encrypt);
        let bytes = save_pdf(&mut doc);

        let err = load_viewer_page_source(&bytes[..], bytes.len() as u64, 1)
            .err()
            .expect("encrypted PDF must be refused");
        assert_eq!(
            err.downcast_ref::<NativeError>().map(|e| e.code),
            Some(NativeErrorCode::Encrypted)
        );

        // `/Encrypt null` is not encrypted and must succeed.
        doc.trailer.set("Encrypt", Object::Null);
        let plain_bytes = save_pdf(&mut doc);
        let (_, loaded_page) =
            load_viewer_page_source(&plain_bytes[..], plain_bytes.len() as u64, 1).unwrap();
        assert_eq!(loaded_page, page);
    }

    #[test]
    fn declined_pages_with_annots_or_group_preserve_keys_and_skip_heavy_loads() {
        let mut doc = Document::with_version("1.7");
        let root_pages = doc.new_object_id();

        let annot_ap = doc.add_object(Stream::new(
            dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 10.into(), 10.into()] },
            b"q 0 0 10 10 re f Q".to_vec(),
        ));
        let annot_dict = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Square",
            "Rect" => vec![0.into(), 0.into(), 10.into(), 10.into()],
            "AP" => dictionary! { "N" => annot_ap },
        });
        let annots_array = doc.add_object(Object::Array(vec![Object::Reference(annot_dict)]));
        let p1_content = doc.add_object(Stream::new(Dictionary::new(), b"q Q".to_vec()));
        let p1_font = doc.add_object(
            dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" },
        );
        let p1_resources = doc.add_object(dictionary! {
            "Font" => dictionary! { "F1" => p1_font },
        });
        let p1 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            "Annots" => annots_array,
            "Contents" => p1_content,
            "Resources" => p1_resources,
        });

        let p2_content = doc.add_object(Stream::new(Dictionary::new(), b"q Q".to_vec()));
        let p2_font = doc.add_object(
            dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Times-Roman" },
        );
        let p2_resources = doc.add_object(dictionary! {
            "Font" => dictionary! { "F2" => p2_font },
        });
        let p2_group = doc.add_object(dictionary! {
            "Type" => "Group",
            "S" => "Transparency",
            "CS" => "DeviceRGB",
            "K" => true,
        });
        let p2 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            "Group" => p2_group,
            "Contents" => p2_content,
            "Resources" => p2_resources,
        });

        let p3_content = doc.add_object(Stream::new(
            Dictionary::new(),
            b"q 0 0 10 10 re f Q".to_vec(),
        ));
        let p3_font = doc.add_object(
            dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Courier" },
        );
        let p3_resources = doc.add_object(dictionary! {
            "Font" => dictionary! { "F3" => p3_font },
        });
        let p3 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            "Contents" => p3_content,
            "Resources" => p3_resources,
        });

        doc.set_object(
            root_pages,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(p1), Object::Reference(p2), Object::Reference(p3)],
                "Count" => 3,
            },
        );
        let icc_profile = doc.add_object(Stream::new(dictionary! { "N" => 3 }, vec![0u8; 64]));
        let output_intent = doc.add_object(dictionary! {
            "Type" => "OutputIntent",
            "S" => "GTS_PDFA1",
            "DestOutputProfile" => icc_profile,
        });
        let ocg = doc.add_object(dictionary! { "Type" => "OCG", "Name" => "Layer1" });
        let oc_props = doc.add_object(dictionary! {
            "OCGs" => vec![Object::Reference(ocg)],
            "D" => dictionary! { "BaseState" => "ON", "OFF" => vec![Object::Reference(ocg)] },
        });
        let cat = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => root_pages,
            "OutputIntents" => vec![Object::Reference(output_intent)],
            "OCProperties" => oc_props,
        });
        doc.trailer.set("Root", cat);

        let bytes = save_pdf(&mut doc);
        let len = bytes.len() as u64;

        // Page 1 (/Annots): key preserved, heavy page & catalog aux objects skipped.
        let (s1, id1) = load_viewer_page_source(&bytes[..], len, 1).unwrap();
        assert_eq!(id1, p1);
        assert!(s1.document.get_dictionary(id1).unwrap().has(b"Annots"));
        assert!(s1.document.objects.contains_key(&annots_array));
        assert!(!s1.document.objects.contains_key(&annot_dict));
        assert!(!s1.document.objects.contains_key(&annot_ap));
        assert!(!s1.document.objects.contains_key(&p1_content));
        assert!(!s1.document.objects.contains_key(&p1_resources));
        assert!(!s1.document.objects.contains_key(&p1_font));
        assert!(!s1.document.objects.contains_key(&output_intent));
        assert!(!s1.document.objects.contains_key(&oc_props));

        // Page 2 (unsupported knockout /Group): group dict inspected, heavy objects skipped.
        let (s2, id2) = load_viewer_page_source(&bytes[..], len, 2).unwrap();
        assert_eq!(id2, p2);
        assert!(s2.document.get_dictionary(id2).unwrap().has(b"Group"));
        assert!(s2.document.objects.contains_key(&p2_group));
        assert!(!s2.document.objects.contains_key(&p2_content));
        assert!(!s2.document.objects.contains_key(&p2_resources));
        assert!(!s2.document.objects.contains_key(&p2_font));

        // Page 3 (clean): Contents, Resources, Font, OutputIntents, OCProperties loaded.
        let (s3, id3) = load_viewer_page_source(&bytes[..], len, 3).unwrap();
        assert_eq!(id3, p3);
        assert!(s3.document.objects.contains_key(&p3_content));
        assert!(s3.document.objects.contains_key(&p3_resources));
        assert!(s3.document.objects.contains_key(&p3_font));
        assert!(s3.document.objects.contains_key(&output_intent));
        assert!(s3.document.objects.contains_key(&icc_profile));
        assert!(s3.document.objects.contains_key(&oc_props));
        assert!(s3.document.objects.contains_key(&ocg));
        // ICC profile stream stays an unread skeleton.
        assert!(s3
            .document
            .get_object(icc_profile)
            .unwrap()
            .as_stream()
            .unwrap()
            .content
            .is_empty());
    }

    #[test]
    fn loads_font_dictionaries_and_descendant_skeletons_without_reading_binary_streams() {
        let mut doc = Document::with_version("1.7");
        let root_pages = doc.new_object_id();

        // Inherited simple font on root `/Pages` with large FontFile2 + ToUnicode + Encoding + Widths.
        let font_file2_payload: Vec<u8> = (0..(128 * 1024))
            .map(|i| ((i * 31 + 7) & 0xff) as u8)
            .collect();
        let font_file2_filter = doc.add_object(Object::Name(b"ASCIIHexDecode".to_vec()));
        let font_file2_len1 = doc.add_object(Object::Integer(font_file2_payload.len() as i64));
        let font_file2_id = doc.add_object(Stream::new(
            dictionary! {
                "Filter" => font_file2_filter,
                "Length1" => font_file2_len1,
            },
            font_file2_payload.clone(),
        ));
        let simple_bbox = doc.add_object(Object::Array(vec![
            0.into(),
            (-200).into(),
            1000.into(),
            800.into(),
        ]));
        let simple_desc = doc.add_object(dictionary! {
            "Type" => "FontDescriptor",
            "FontName" => "InheritedSans",
            "Flags" => 32,
            "FontBBox" => simple_bbox,
            "FontFile2" => font_file2_id,
        });
        let indirect_width_elem = doc.add_object(Object::Integer(556));
        let simple_widths = doc.add_object(Object::Array(vec![
            Object::Integer(278),
            Object::Reference(indirect_width_elem),
        ]));
        let enc_diffs = doc.add_object(Object::Array(vec![
            Object::Integer(65),
            Object::Name(b"A".to_vec()),
        ]));
        let simple_encoding = doc.add_object(dictionary! {
            "Type" => "Encoding",
            "BaseEncoding" => "WinAnsiEncoding",
            "Differences" => enc_diffs,
        });
        let simple_tounicode_payload = vec![b'U'; 32 * 1024];
        let simple_tounicode = doc.add_object(Stream::new(
            Dictionary::new(),
            simple_tounicode_payload.clone(),
        ));
        let inherited_font = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "TrueType",
            "BaseFont" => "InheritedSans",
            "FirstChar" => 65,
            "LastChar" => 66,
            "Widths" => simple_widths,
            "Encoding" => simple_encoding,
            "FontDescriptor" => simple_desc,
            "ToUnicode" => simple_tounicode,
        });
        let inherited_font_dict = doc.add_object(dictionary! { "FInherited" => inherited_font });
        let inherited_resources = doc.add_object(dictionary! { "Font" => inherited_font_dict });

        // Direct Type0 composite font on Page 1 with CIDFontType2, indirect W,
        // CIDToGIDMap stream, FontFile3 stream, ToUnicode stream, custom Encoding CMap stream.
        let font_file3_payload: Vec<u8> = (0..(128 * 1024))
            .map(|i| ((i * 17 + 3) & 0xff) as u8)
            .collect();
        let font_file3_id = doc.add_object(Stream::new(
            dictionary! { "Subtype" => "CIDFontType0C" },
            font_file3_payload.clone(),
        ));
        let cid_desc = doc.add_object(dictionary! {
            "Type" => "FontDescriptor",
            "FontName" => "CompositeSerif",
            "FontFile3" => font_file3_id,
        });
        let cid_sys_info = doc.add_object(dictionary! {
            "Registry" => Object::string_literal("Adobe"),
            "Ordering" => Object::string_literal("Identity"),
            "Supplement" => 0,
        });
        let w_sub_array = doc.add_object(Object::Array(vec![500.into(), 600.into()]));
        let cid_w = doc.add_object(Object::Array(vec![
            Object::Integer(1),
            Object::Reference(w_sub_array),
        ]));
        let cid_to_gid_payload: Vec<u8> = (0..(64 * 1024)).map(|i| (i & 0xff) as u8).collect();
        let cid_to_gid_id =
            doc.add_object(Stream::new(Dictionary::new(), cid_to_gid_payload.clone()));
        let cid_font = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "CIDFontType2",
            "BaseFont" => "CompositeSerif",
            "CIDSystemInfo" => cid_sys_info,
            "FontDescriptor" => cid_desc,
            "DW" => 1000,
            "W" => cid_w,
            "CIDToGIDMap" => cid_to_gid_id,
        });
        let descendants_arr = doc.add_object(Object::Array(vec![Object::Reference(cid_font)]));
        let type0_encoding_cmap = doc.add_object(Stream::new(
            dictionary! { "WMode" => 0 },
            vec![b'C'; 16 * 1024],
        ));
        let type0_tounicode = doc.add_object(Stream::new(Dictionary::new(), vec![b'T'; 16 * 1024]));
        let type0_font = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type0",
            "BaseFont" => "CompositeSerif",
            "Encoding" => type0_encoding_cmap,
            "DescendantFonts" => descendants_arr,
            "ToUnicode" => type0_tounicode,
        });

        // Self-cyclic font to verify font loader terminates cleanly.
        let cyclic_font = doc.new_object_id();
        doc.set_object(
            cyclic_font,
            dictionary! {
                "Type" => "Font",
                "Subtype" => "Type0",
                "DescendantFonts" => vec![Object::Reference(cyclic_font)],
            },
        );

        // Form XObject on Page 1 with its own `/Font` + `/FontFile` skeleton.
        let form_font_file = doc.add_object(Stream::new(
            dictionary! { "Length1" => 64, "Length2" => 64, "Length3" => 0 },
            vec![b'P'; 32 * 1024],
        ));
        let form_font_desc = doc.add_object(dictionary! {
            "Type" => "FontDescriptor",
            "FontName" => "FormType1",
            "FontFile" => form_font_file,
        });
        let form_font = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "FormType1",
            "FontDescriptor" => form_font_desc,
        });
        let form_xobj = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                "Resources" => dictionary! { "Font" => dictionary! { "FForm" => form_font } },
            },
            b"BT /FForm 12 Tf (hi) Tj ET".to_vec(),
        ));

        let p1_content = doc.add_object(Stream::new(
            Dictionary::new(),
            b"BT /FInherited 12 Tf (A) Tj /FCid 12 Tf <0001> Tj ET /Fm0 Do".to_vec(),
        ));
        let p1 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => p1_content,
            "Resources" => dictionary! {
                "Font" => dictionary! { "FCid" => type0_font, "FCyc" => cyclic_font },
                "XObject" => dictionary! { "Fm0" => form_xobj },
            },
        });

        // Distant Page 2 with its own font + 128 KB FontFile2 that must remain untouched.
        let other_font_file =
            doc.add_object(Stream::new(Dictionary::new(), vec![b'Z'; 128 * 1024]));
        let other_font_desc = doc.add_object(dictionary! {
            "Type" => "FontDescriptor",
            "FontName" => "Page2Only",
            "FontFile2" => other_font_file,
        });
        let other_font = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "TrueType",
            "BaseFont" => "Page2Only",
            "FontDescriptor" => other_font_desc,
        });
        let p2 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "FOther" => other_font } },
        });

        doc.set_object(
            root_pages,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(p1), Object::Reference(p2)],
                "Count" => 2,
                "Resources" => inherited_resources,
            },
        );
        let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root_pages });
        doc.trailer.set("Root", cat);

        let bytes = save_pdf(&mut doc);
        let len = bytes.len() as u64;
        let recording = RecordingSource::new(&bytes);

        let (sparse, page_id) = load_viewer_page_source(&recording, len, 1).unwrap();
        assert_eq!(page_id, p1);

        // Every font dictionary and metadata/skeleton target on Page 1 (direct,
        // inherited, descendant CIDFont, and Form XObject) must be loaded.
        for expected_id in [
            inherited_resources,
            inherited_font_dict,
            inherited_font,
            simple_widths,
            indirect_width_elem,
            simple_encoding,
            enc_diffs,
            simple_desc,
            simple_bbox,
            font_file2_id,
            font_file2_filter,
            font_file2_len1,
            simple_tounicode,
            type0_font,
            type0_encoding_cmap,
            type0_tounicode,
            descendants_arr,
            cid_font,
            cid_sys_info,
            cid_w,
            w_sub_array,
            cid_to_gid_id,
            cid_desc,
            font_file3_id,
            cyclic_font,
            form_xobj,
            form_font,
            form_font_desc,
            form_font_file,
        ] {
            assert!(
                sparse.document.objects.contains_key(&expected_id),
                "expected font/metadata object {expected_id:?} to be loaded"
            );
        }

        // Page 2's font graph must stay completely unloaded.
        assert!(!sparse.document.objects.contains_key(&p2));
        assert!(!sparse.document.objects.contains_key(&other_font));
        assert!(!sparse.document.objects.contains_key(&other_font_desc));
        assert!(!sparse.document.objects.contains_key(&other_font_file));

        // All binary streams must remain unread skeletons with empty `content`,
        // their interior bytes never fetched during dictionary loading, yet
        // readable on demand via `raw_stream`.
        for (stream_id, expected_bytes) in [
            (font_file2_id, font_file2_payload.as_slice()),
            (font_file3_id, font_file3_payload.as_slice()),
            (cid_to_gid_id, cid_to_gid_payload.as_slice()),
            (simple_tounicode, simple_tounicode_payload.as_slice()),
        ] {
            let stream = sparse
                .document
                .get_object(stream_id)
                .unwrap()
                .as_stream()
                .unwrap();
            assert!(
                stream.content.is_empty(),
                "stream {stream_id:?} must stay a skeleton during load"
            );
            let (_, start, stream_len) = sparse.stream_range(stream_id).unwrap();
            assert_eq!(stream_len, expected_bytes.len() as u64);
            // Interior past the initial 4 KB object-header parse window and
            // before the 64-byte `endstream` check must never have been read.
            let interior_start = start + (FIRST_WINDOW_BYTES as u64) + 1024;
            let interior_end = start + stream_len - 256;
            assert!(
                !recording.overlaps(interior_start, interior_end),
                "stream {stream_id:?} binary interior [{interior_start}..{interior_end}] was read eagerly"
            );
            // Demand range read returns exact payload.
            let loaded = sparse.raw_stream(stream_id, 256 * 1024).unwrap();
            assert_eq!(loaded, expected_bytes);
        }
    }

    #[test]
    fn sparse_viewer_load_outperforms_eager_session_on_large_nested_pdf() {
        let (bytes, _, _, page_ids) = build_nested_pdf(20, 50, true);
        let len = bytes.len() as u64;
        let target_page = 523_u32;

        let eager_rec = RecordingSource::new(&bytes);
        let eager_start = std::time::Instant::now();
        let mut session = ScanCleanupSourceSession::open(&eager_rec, len).unwrap();
        let eager_resolved = session.ensure_pages_loaded(&[target_page]).unwrap();
        let eager_elapsed = eager_start.elapsed();
        let eager_objects = session.source().document.objects.len();
        let eager_bytes = eager_rec.total_bytes_read();
        let eager_reads = eager_rec.read_count();

        let sparse_rec = RecordingSource::new(&bytes);
        let sparse_start = std::time::Instant::now();
        let (sparse, sparse_page_id) =
            load_viewer_page_source(&sparse_rec, len, target_page).unwrap();
        let sparse_elapsed = sparse_start.elapsed();
        let sparse_objects = sparse.document.objects.len();
        let sparse_bytes = sparse_rec.total_bytes_read();
        let sparse_reads = sparse_rec.read_count();

        assert_eq!(sparse_page_id, eager_resolved[0].1);
        assert_eq!(sparse_page_id, page_ids[(target_page - 1) as usize]);

        // Prove massive sparsity reduction in objects parsed and range I/O.
        assert!(
            sparse_objects * 25 < eager_objects,
            "expected >25x fewer objects: sparse={sparse_objects}, eager={eager_objects}"
        );
        assert!(
            sparse_bytes * 10 < eager_bytes,
            "expected >10x fewer bytes read: sparse={sparse_bytes}, eager={eager_bytes}"
        );
        assert!(
            sparse_reads * 10 < eager_reads,
            "expected >10x fewer range reads: sparse={sparse_reads}, eager={eager_reads}"
        );

        eprintln!(
            "viewer_source perf (1000-page nested, page {target_page}): \
             eager={{objs:{eager_objects}, reads:{eager_reads}, bytes:{eager_bytes}, time:{eager_elapsed:?}}} \
             sparse={{objs:{sparse_objects}, reads:{sparse_reads}, bytes:{sparse_bytes}, time:{sparse_elapsed:?}}}"
        );
    }

    #[test]
    fn compressed_object_streams_skip_unrelated_page_containers() {
        // Put pages 1..=20 in ObjStm 10 (with 32 KB padding) and pages 21..=40
        // in ObjStm 11 behind a PDF 1.5 cross-reference stream. Loading page 30
        // must never read ObjStm 10's byte range.
        let encode_objstm = |entries: &[(u32, String)]| -> (usize, Vec<u8>) {
            let mut header = String::new();
            let mut body = String::new();
            for (number, text) in entries {
                header.push_str(&format!("{number} {} ", body.len()));
                body.push_str(text);
                body.push('\n');
            }
            let first = header.len();
            let mut full = header.into_bytes();
            full.extend_from_slice(body.as_bytes());
            (first, full)
        };

        let mut pdf = b"%PDF-1.7\n".to_vec();
        let mut offsets: BTreeMap<u32, (u8, u64, u64)> = BTreeMap::new();

        // Direct objects: 1 = Catalog, 2 = Root /Pages, 3 = padding blob between ObjStms.
        let kids: String = (100..140u32)
            .map(|n| format!("{n} 0 R"))
            .collect::<Vec<_>>()
            .join(" ");
        for (num, body) in [
            (1u32, "<< /Type /Catalog /Pages 2 0 R >>".to_string()),
            (2u32, format!("<< /Type /Pages /Kids [{kids}] /Count 40 >>")),
        ] {
            offsets.insert(num, (1, pdf.len() as u64, 0));
            pdf.extend_from_slice(format!("{num} 0 obj\n{body}\nendobj\n").as_bytes());
        }

        // Leading spacer past `FIRST_WINDOW_BYTES` (4 KiB) so parsing catalog /
        // root `/Pages` never overlaps ObjStm A.
        offsets.insert(3, (1, pdf.len() as u64, 0));
        let lead_spacer = vec![b' '; 16 * 1024];
        pdf.extend_from_slice(
            format!("3 0 obj\n<< /Length {} >>\nstream\n", lead_spacer.len()).as_bytes(),
        );
        pdf.extend_from_slice(&lead_spacer);
        pdf.extend_from_slice(b"\nendstream\nendobj\n");

        let group_a: Vec<(u32, String)> = (100..120u32)
            .map(|n| {
                (
                    n,
                    format!(
                        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Marker (OBJSTM_A_{n}) >>"
                    ),
                )
            })
            .collect();
        let (first_a, mut data_a) = encode_objstm(&group_a);
        data_a.extend_from_slice(&vec![b' '; 32 * 1024]);
        let objstm_a_start = pdf.len() as u64;
        offsets.insert(10, (1, objstm_a_start, 0));
        pdf.extend_from_slice(
            format!(
                "10 0 obj\n<< /Type /ObjStm /N {} /First {first_a} /Length {} >>\nstream\n",
                group_a.len(),
                data_a.len()
            )
            .as_bytes(),
        );
        pdf.extend_from_slice(&data_a);
        pdf.extend_from_slice(b"\nendstream\nendobj\n");
        let objstm_a_end = pdf.len() as u64;

        // Trailing spacer past `TAIL_BYTES` (64 KiB) so the terminal `startxref`
        // tail read never reaches ObjStm A.
        offsets.insert(4, (1, pdf.len() as u64, 0));
        let trail_spacer = vec![b' '; 96 * 1024];
        pdf.extend_from_slice(
            format!("4 0 obj\n<< /Length {} >>\nstream\n", trail_spacer.len()).as_bytes(),
        );
        pdf.extend_from_slice(&trail_spacer);
        pdf.extend_from_slice(b"\nendstream\nendobj\n");

        let group_b: Vec<(u32, String)> = (120..140u32)
            .map(|n| {
                (
                    n,
                    format!(
                        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Marker (OBJSTM_B_{n}) >>"
                    ),
                )
            })
            .collect();
        let (first_b, data_b) = encode_objstm(&group_b);
        offsets.insert(11, (1, pdf.len() as u64, 0));
        pdf.extend_from_slice(
            format!(
                "11 0 obj\n<< /Type /ObjStm /N {} /First {first_b} /Length {} >>\nstream\n",
                group_b.len(),
                data_b.len()
            )
            .as_bytes(),
        );
        pdf.extend_from_slice(&data_b);
        pdf.extend_from_slice(b"\nendstream\nendobj\n");

        for (slot, (num, _)) in group_a.iter().enumerate() {
            offsets.insert(*num, (2, 10, slot as u64));
        }
        for (slot, (num, _)) in group_b.iter().enumerate() {
            offsets.insert(*num, (2, 11, slot as u64));
        }

        // Write cross-reference stream object 140.
        let xref_offset = pdf.len() as u64;
        offsets.insert(140, (1, xref_offset, 0));
        let size = 141u32;
        let mut xref_data = Vec::with_capacity((size as usize) * 7);
        for num in 0..size {
            let (kind, f2, f3) = offsets.get(&num).copied().unwrap_or((0, 0, 65535));
            xref_data.push(kind);
            xref_data.extend_from_slice(&(f2 as u32).to_be_bytes());
            xref_data.extend_from_slice(&(f3 as u16).to_be_bytes());
        }
        pdf.extend_from_slice(
            format!(
                "140 0 obj\n<< /Type /XRef /Size {size} /W [1 4 2] /Root 1 0 R /Length {} >>\nstream\n",
                xref_data.len()
            )
            .as_bytes(),
        );
        pdf.extend_from_slice(&xref_data);
        pdf.extend_from_slice(
            format!("\nendstream\nendobj\nstartxref\n{xref_offset}\n%%EOF\n").as_bytes(),
        );

        let len = pdf.len() as u64;
        let eager = SourcePdf::open(&pdf[..], len).unwrap();
        let expected_id = PageTreeResolver::new(&eager.document)
            .unwrap()
            .page_id(&eager.document, 30)
            .unwrap();
        assert_eq!(expected_id, (129, 0));

        let recording = RecordingSource::new(&pdf);
        let (sparse, page_id) = load_viewer_page_source(&recording, len, 30).unwrap();
        assert_eq!(page_id, expected_id);
        assert!(sparse.document.objects.contains_key(&(129, 0)));
        assert!(!sparse.document.objects.contains_key(&(100, 0)));
        assert!(!sparse.document.objects.contains_key(&(120, 0)));
        assert!(
            !recording.overlaps(objstm_a_start, objstm_a_end),
            "ObjStm A [{objstm_a_start}..{objstm_a_end}] for distant pages must never be read"
        );
    }

    #[test]
    fn viewer_text_annotation_metadata_loads_only_visible_active_appearances_sparsely() {
        let mut doc = Document::with_version("1.7");
        let root_pages_id = doc.new_object_id();

        let page_font = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
            "Encoding" => "WinAnsiEncoding",
        });
        let cmap_bytes = b"begincmap\n1 begincodespacerange <0000> <FFFF> endcodespacerange\n1 beginbfrange <0000> <FFFF> <0000> endbfrange\nendcmap";
        let mut cmap_stream = Stream::new(dictionary! {}, cmap_bytes.to_vec());
        let _ = cmap_stream.compress();
        let cmap_id = doc.add_object(cmap_stream);
        let cid_font = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "CIDFontType2",
            "BaseFont" => "AnnotCID",
            "DW" => 600,
        });
        let annot_font = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type0",
            "BaseFont" => "AnnotCID",
            "Encoding" => "Identity-H",
            "DescendantFonts" => vec![cid_font.into()],
            "ToUnicode" => cmap_id,
        });

        let mut nested_form = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 100.into(), 20.into()],
            },
            b"BT /FA 10 Tf 0 4 Td <0046006D> Tj ET".to_vec(),
        );
        let _ = nested_form.compress();
        let nested_form_id = doc.add_object(nested_form);

        let mut active_yes_stream = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 120.into(), 24.into()],
                "Resources" => dictionary! {
                    "Font" => dictionary! { "FA" => annot_font },
                    "XObject" => dictionary! { "Sub" => nested_form_id },
                },
            },
            b"BT /FA 12 Tf 4 6 Td <005900650073> Tj ET /Sub Do".to_vec(),
        );
        let _ = active_yes_stream.compress();
        let active_yes_id = doc.add_object(active_yes_stream);

        let padded_marker = |marker: &[u8], trailing: usize| {
            let mut buf = vec![b' '; 8192];
            buf[0..2].copy_from_slice(b"% ");
            buf.extend_from_slice(marker);
            buf.extend_from_slice(&vec![b' '; trailing]);
            buf
        };

        let unused_off_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 120.into(), 24.into()],
            },
            padded_marker(b"UNUSED_OFF_STATE_MARKER_", 4096),
        ));

        let rollover_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 120.into(), 24.into()],
            },
            padded_marker(b"UNUSED_ROLLOVER_MARKER_", 4096),
        ));

        let visible_widget_id = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "F" => 4,
            "Rect" => vec![72.into(), 600.into(), 192.into(), 624.into()],
            "AS" => "Yes",
            "AP" => dictionary! {
                "N" => dictionary! {
                    "Yes" => active_yes_id,
                    "Off" => unused_off_id,
                },
                "R" => rollover_id,
            },
        });

        let hidden_ap_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 100.into(), 20.into()],
            },
            padded_marker(b"HIDDEN_AP_MARKER_", 4096),
        ));
        let hidden_annot_id = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "FreeText",
            "F" => 2, // Hidden
            "Rect" => vec![72.into(), 550.into(), 172.into(), 570.into()],
            "AP" => dictionary! { "N" => hidden_ap_id },
        });
        let noview_annot_id = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "FreeText",
            "F" => 36, // Print | NoView
            "Rect" => vec![72.into(), 500.into(), 172.into(), 520.into()],
            "AP" => dictionary! { "N" => hidden_ap_id },
        });

        let mut page1_content = Stream::new(
            dictionary! {},
            b"BT /F1 12 Tf 72 720 Td (PageOne) Tj ET".to_vec(),
        );
        let _ = page1_content.compress();
        let page1_content_id = doc.add_object(page1_content);
        let page1_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => page_font } },
            "Contents" => page1_content_id,
            "Annots" => vec![visible_widget_id.into(), hidden_annot_id.into(), noview_annot_id.into()],
        });

        // 80 KiB trailing padding keeps all unread markers well before the
        // 64 KiB `TAIL_BYTES` startxref read window.
        let distant_content_id = doc.add_object(Stream::new(
            dictionary! {},
            padded_marker(b"DISTANT_PAGE_MARKER_", 80 * 1024),
        ));
        let page2_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => page_font } },
            "Contents" => distant_content_id,
        });

        doc.set_object(
            root_pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page1_id.into(), page2_id.into()],
                "Count" => 2,
            },
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => root_pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        let bytes = save_pdf(&mut doc);

        let unused_off_pos = find_subslice(&bytes, b"UNUSED_OFF_STATE_MARKER_").unwrap() as u64;
        let rollover_pos = find_subslice(&bytes, b"UNUSED_ROLLOVER_MARKER_").unwrap() as u64;
        let hidden_ap_pos = find_subslice(&bytes, b"HIDDEN_AP_MARKER_").unwrap() as u64;
        let distant_pos = find_subslice(&bytes, b"DISTANT_PAGE_MARKER_").unwrap() as u64;

        // Without annotation text, annotation dictionaries are not loaded at all.
        let rec_no_annot = RecordingSource::new(&bytes);
        let (pdf_no_annot, resolved_no_annot) =
            load_viewer_page_text_source(&rec_no_annot, bytes.len() as u64, 1, false).unwrap();
        assert_eq!(resolved_no_annot, page1_id);
        assert!(!pdf_no_annot
            .document
            .objects
            .contains_key(&visible_widget_id));

        // With annotation text, only visible active /AP /N metadata is loaded;
        // stream bodies remain unread skeletons and hidden/unselected/distant data is untouched.
        let rec = RecordingSource::new(&bytes);
        let (pdf, resolved_id) =
            load_viewer_page_text_source(&rec, bytes.len() as u64, 1, true).unwrap();
        assert_eq!(resolved_id, page1_id);
        assert!(pdf.document.objects.contains_key(&active_yes_id));
        assert!(pdf.document.objects.contains_key(&nested_form_id));
        assert!(pdf.document.objects.contains_key(&cmap_id));
        assert!(!pdf.document.objects.contains_key(&unused_off_id));
        assert!(!pdf.document.objects.contains_key(&rollover_id));
        assert!(!pdf.document.objects.contains_key(&hidden_ap_id));
        assert!(!pdf.document.objects.contains_key(&distant_content_id));
        assert!(pdf
            .document
            .get_object(page1_content_id)
            .unwrap()
            .as_stream()
            .unwrap()
            .content
            .is_empty());
        assert!(pdf
            .document
            .get_object(active_yes_id)
            .unwrap()
            .as_stream()
            .unwrap()
            .content
            .is_empty());
        assert!(pdf
            .document
            .get_object(nested_form_id)
            .unwrap()
            .as_stream()
            .unwrap()
            .content
            .is_empty());
        assert!(pdf
            .document
            .get_object(cmap_id)
            .unwrap()
            .as_stream()
            .unwrap()
            .content
            .is_empty());

        let opts = crate::viewer_text::TextOptions {
            include_marked_content: false,
            disable_normalization: true,
            text_box: crate::viewer_text::TextBox::Media,
            apply_actual_text: true,
            include_annotation_text: true,
            omit_unmapped_text: false,
        };
        let raw = crate::viewer_text::read_page_text(&pdf, resolved_id, &opts).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        let joined: String = json["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| {
                let s = e.get("str")?.as_str()?;
                let eol = e
                    .get("hasEOL")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                Some(if eol { format!("{s}\n") } else { s.to_string() })
            })
            .collect();
        assert_eq!(joined, "PageOne\nYesFm");
        assert!(!rec.overlaps(unused_off_pos, unused_off_pos + 24));
        assert!(!rec.overlaps(rollover_pos, rollover_pos + 23));
        assert!(!rec.overlaps(hidden_ap_pos, hidden_ap_pos + 17));
        assert!(!rec.overlaps(distant_pos, distant_pos + 20));
    }

    #[test]
    fn viewer_text_real_annotation_fixtures_match_pdfjs_catalog_and_ocr_probe_contract() {
        let fixtures_root =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
        let opts = crate::viewer_text::TextOptions {
            include_marked_content: false,
            disable_normalization: true,
            text_box: crate::viewer_text::TextBox::Media,
            apply_actual_text: true,
            include_annotation_text: true,
            omit_unmapped_text: false,
        };
        let expected: &[(&str, u32, &str)] = &[
            (
                "electron/generated-text.pdf",
                1,
                "Hello Arabic world\nOther\nSome more text\nПервый\nFirst text box\nSecond text box",
            ),
            (
                "electron/interop/stock-pdfjs-save-of-synthetic.pdf",
                1,
                "EVB annotation interoperability corpus\nAll annotation dictionaries below use fixed identities and dates.\neditable text box\nhighlight\nsquare shape\nStock-authored annotation editor",
            ),
            (
                "electron/interop/synthetic-annotation-interoperability.pdf",
                1,
                "EVB annotation interoperability corpus\nAll annotation dictionaries below use fixed identities and dates.\neditable text box\nhighlight\nsquare shape",
            ),
            ("electron/pdf-preservation/forms.pdf", 1, "VISIBLE"),
            ("electron/pdf-preservation/forms.pdf", 2, "REMOVED-SECRET"),
            ("electron/pdf-preservation/shared-field.pdf", 1, "SHARED-VALUE"),
            ("electron/pdf-preservation/shared-field.pdf", 2, "SHARED-VALUE"),
            ("electron/pdf-preservation/signed.pdf", 1, ""),
            ("electron/semtext/short-hebrew.pdf", 1, "הַקְּדֻשָּׁה וְהַטָּהֳרָה"),
            ("electron/semtext/malformed.pdf", 1, "Foreign text"),
            ("electron/semtext/asymmetric-frame.pdf", 1, "Asymmetric frame"),
            ("electron/semtext/compact.pdf", 1, "W"),
            (
                "electron/freetext-lifecycle-test.pdf",
                1,
                "FreeText Lifecycle Test\nThis PDF contains reachable FreeText and Popup annotations.",
            ),
            ("pdf-raster/policy.pdf", 1, ""),
            ("pdf-raster/signed-crop.pdf", 1, ""),
        ];

        for &(rel, page_no, want_text) in expected {
            let bytes = std::fs::read(fixtures_root.join(rel)).unwrap();
            let (pdf, page_id) =
                load_viewer_page_text_source(bytes.as_slice(), bytes.len() as u64, page_no, true)
                    .unwrap();
            let raw = crate::viewer_text::read_page_text(&pdf, page_id, &opts).unwrap();
            assert_ne!(
                raw, b"null",
                "expected non-null extraction for {rel}#p{page_no}"
            );
            let json: serde_json::Value = serde_json::from_slice(&raw).unwrap();
            let got: String = json["items"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|e| {
                    let s = e.get("str")?.as_str()?;
                    let eol = e
                        .get("hasEOL")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false);
                    Some(if eol { format!("{s}\n") } else { s.to_string() })
                })
                .collect();
            assert_eq!(got, want_text, "text mismatch for {rel}#p{page_no}");
            if rel == "electron/semtext/short-hebrew.pdf" {
                let item = &json["items"][0];
                assert_eq!(item["dir"], "rtl");
                assert_eq!(item["actualText"], true);
            }
        }
    }

    #[test]
    fn range_cache_coalesces_overlapping_reads_and_enforces_byte_and_span_bounds() {
        use crate::pdf_source::range_cache::{
            RangeCacheSource, RANGE_CACHE_MAX_BYTES, RANGE_CACHE_MAX_SINGLE_SPAN_BYTES,
            RANGE_CACHE_MAX_SPANS,
        };

        let payload: Vec<u8> = (0..(512 * 1024))
            .map(|i| ((i * 31 + 7) & 0xff) as u8)
            .collect();
        let rec = RecordingSource::new(&payload);
        let cached = RangeCacheSource::new(&rec);

        // Read [0..4096), then overlapping [2048..6144): only [4096..6144) hits host.
        let mut a = vec![0u8; 4096];
        cached.read_at(0, &mut a).unwrap();
        assert_eq!(a, payload[0..4096]);
        assert_eq!(rec.read_count(), 1);
        assert_eq!(rec.total_bytes_read(), 4096);

        let mut b = vec![0u8; 4096];
        cached.read_at(2048, &mut b).unwrap();
        assert_eq!(b, payload[2048..6144]);
        assert_eq!(rec.read_count(), 2);
        assert_eq!(rec.total_bytes_read(), 6144);

        // Full hit inside merged [0..6144): zero host reads.
        let mut c = vec![0u8; 1024];
        cached.read_at(1000, &mut c).unwrap();
        assert_eq!(c, payload[1000..2024]);
        assert_eq!(rec.read_count(), 2);

        // Cached prefix returns contiguous cached bytes without host reads.
        let prefix = cached.cached_prefix(500, 4096).unwrap();
        assert_eq!(prefix, payload[500..4596]);
        assert_eq!(rec.read_count(), 2);

        // Out-of-bounds read returns an error and never poisons the cache.
        let before_bytes = cached.cached_bytes();
        let mut oob = vec![0xAAu8; 256];
        assert!(cached.read_at(payload.len() as u64, &mut oob).is_err());
        assert!(cached.read_at(u64::MAX - 8, &mut oob).is_err());
        assert_eq!(cached.cached_bytes(), before_bytes);

        // Large (>64 KiB) read bypasses cache insertion so it never evicts metadata.
        let mut big = vec![0u8; RANGE_CACHE_MAX_SINGLE_SPAN_BYTES + 4096];
        cached.read_at(128 * 1024, &mut big).unwrap();
        assert_eq!(big, payload[128 * 1024..128 * 1024 + big.len()]);
        assert!(cached.cached_bytes() <= RANGE_CACHE_MAX_BYTES);

        // Flood with 100 disjoint 8 KiB reads and verify strict byte + span bounds.
        let mut chunk = vec![0u8; 8 * 1024];
        for i in 0..100u64 {
            let off = (i * 4096) % ((payload.len() - chunk.len()) as u64);
            cached.read_at(off, &mut chunk).unwrap();
            assert_eq!(chunk, payload[off as usize..off as usize + chunk.len()]);
            assert!(cached.cached_bytes() <= RANGE_CACHE_MAX_BYTES);
            assert!(cached.cached_spans() <= RANGE_CACHE_MAX_SPANS);
        }
    }

    #[test]
    fn load_viewer_image_source_skips_fonts_contents_and_sibling_xobjects() {
        let mut doc = Document::with_version("1.7");
        let root_pages = doc.new_object_id();

        // Heavy unrelated font + sibling image + content stream + indirect geometry on Page 1.
        let unrelated_font_file =
            doc.add_object(Stream::new(Dictionary::new(), vec![b'F'; 32 * 1024]));
        let unrelated_font_desc = doc.add_object(dictionary! {
            "Type" => "FontDescriptor",
            "FontName" => "UnrelatedFont",
            "FontFile2" => unrelated_font_file,
        });
        let unrelated_font = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "TrueType",
            "BaseFont" => "UnrelatedFont",
            "FontDescriptor" => unrelated_font_desc,
        });
        let sibling_img = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 4,
                "Height" => 4,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
            },
            vec![42u8; 48],
        ));
        let ext_gs = doc.add_object(dictionary! { "Type" => "ExtGState", "ca" => 1.0 });
        let media_box = doc.add_object(Object::Array(vec![
            0.into(),
            0.into(),
            200.into(),
            200.into(),
        ]));

        // Target image inside a Form XObject with Indexed stream palette + 8-bit SMask.
        let palette_stream = doc.add_object(Stream::new(
            Dictionary::new(),
            vec![10, 20, 30, 200, 150, 100],
        ));
        let smask = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 2,
                "Height" => 1,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            vec![64, 192],
        ));
        let target_img = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 2,
                "Height" => 1,
                "ColorSpace" => Object::Array(vec![
                    Object::Name(b"Indexed".to_vec()),
                    Object::Name(b"DeviceRGB".to_vec()),
                    Object::Integer(1),
                    Object::Reference(palette_stream),
                ]),
                "BitsPerComponent" => 8,
                "SMask" => smask,
            },
            vec![0, 1],
        ));
        let form = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "ImTarget" => target_img, "ImSib2" => sibling_img },
                    "Font" => dictionary! { "FForm" => unrelated_font },
                },
            },
            b"/ImTarget Do".to_vec(),
        ));
        let content = doc.add_object(Stream::new(Dictionary::new(), b"/Fm0 Do".to_vec()));
        let p1 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => media_box,
            "Contents" => content,
            "Resources" => dictionary! {
                "Font" => dictionary! { "F0" => unrelated_font },
                "ExtGState" => dictionary! { "GS0" => ext_gs },
                "XObject" => dictionary! { "Fm0" => form, "ImSib" => sibling_img },
            },
        });
        doc.set_object(
            root_pages,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(p1)],
                "Count" => 1,
            },
        );
        let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root_pages });
        doc.trailer.set("Root", cat);

        let bytes = save_pdf(&mut doc);
        let len = bytes.len() as u64;

        let img_rec = RecordingSource::new(&bytes);
        let (img_pdf, page_id) =
            load_viewer_image_source(RangeCacheSource::new(&img_rec), len, 1, b"Fm0/ImTarget")
                .unwrap();
        assert_eq!(page_id, p1);
        assert!(img_pdf.document.objects.contains_key(&target_img));
        assert!(img_pdf.document.objects.contains_key(&smask));
        assert!(img_pdf.document.objects.contains_key(&palette_stream));
        assert!(!img_pdf.document.objects.contains_key(&content));
        assert!(!img_pdf.document.objects.contains_key(&unrelated_font));
        assert!(!img_pdf.document.objects.contains_key(&unrelated_font_desc));
        assert!(!img_pdf.document.objects.contains_key(&unrelated_font_file));
        assert!(!img_pdf.document.objects.contains_key(&sibling_img));
        assert!(!img_pdf.document.objects.contains_key(&ext_gs));
        assert!(!img_pdf.document.objects.contains_key(&media_box));

        // Full op 53 decode matches expected RGBA8 and stays lighter than full page load.
        let decode_rec = RecordingSource::new(&bytes);
        let mut rgba = Vec::new();
        let report = crate::scan_cleanup_pdf::viewer::images::decode_page_image(
            &decode_rec,
            len,
            br#"{"pageNumber":1,"resource":"Fm0/ImTarget"}"#,
            &mut rgba,
        )
        .unwrap();
        assert!(matches!(
            report,
            crate::scan_cleanup_pdf::viewer::images::DecodePageImageReport::Decoded {
                width: 2,
                height: 1,
                has_alpha: true,
                ..
            }
        ));
        assert_eq!(rgba, vec![10, 20, 30, 64, 200, 150, 100, 192]);

        let page_rec = RecordingSource::new(&bytes);
        let _ = load_viewer_page_source(&page_rec, len, 1).unwrap();
        assert!(
            decode_rec.read_count() < page_rec.read_count(),
            "cached targeted image decode ({} reads) should use fewer host reads than full page load ({} reads)",
            decode_rec.read_count(),
            page_rec.read_count()
        );
    }

    #[test]
    fn load_viewer_image_source_handles_inherited_resources_named_cs_and_group_rules() {
        let mut doc = Document::with_version("1.7");
        let root_pages = doc.new_object_id();

        let null_res = doc.add_object(Object::Null);
        let palette_stream =
            doc.add_object(Stream::new(Dictionary::new(), vec![1, 2, 3, 250, 240, 230]));
        let named_base = doc.add_object(Object::Name(b"DeviceRGB".to_vec()));
        let named_indexed = doc.add_object(Object::Array(vec![
            Object::Name(b"Indexed".to_vec()),
            Object::Name(b"BaseRGB".to_vec()),
            Object::Integer(1),
            Object::Reference(palette_stream),
        ]));
        let img = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 2,
                "Height" => 1,
                "ColorSpace" => "IdxNamed",
                "BitsPerComponent" => 8,
            },
            vec![0, 1],
        ));
        let inherited_res = doc.add_object(dictionary! {
            "ColorSpace" => dictionary! {
                "BaseRGB" => named_base,
                "IdxNamed" => named_indexed,
            },
            "XObject" => dictionary! { "Im0" => img },
        });
        let annot = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "Rect" => vec![0.into(), 0.into(), 10.into(), 10.into()],
        });
        let supported_group = doc.add_object(dictionary! {
            "Type" => "Group",
            "S" => "Transparency",
            "CS" => "DeviceRGB",
        });
        let knockout_group = doc.add_object(dictionary! {
            "Type" => "Group",
            "S" => "Transparency",
            "CS" => "DeviceRGB",
            "K" => true,
        });

        // Page 1: indirect `/Resources null` falls through to ancestor `/Pages` `/Resources`
        // and carries a supported Transparency `/Group`.
        let p1 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "Resources" => null_res,
            "Group" => supported_group,
        });
        // Page 2: carries non-empty `/Annots`, must decline like `PageRead::Paint`.
        let p2 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "Annots" => vec![Object::Reference(annot)],
        });
        // Page 3: carries unsupported knockout `/Group`, must decline like `PageRead::Paint`.
        let p3 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "Group" => knockout_group,
        });
        doc.set_object(
            root_pages,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(p1), Object::Reference(p2), Object::Reference(p3)],
                "Count" => 3,
                "Resources" => inherited_res,
            },
        );
        let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root_pages });
        doc.trailer.set("Root", cat);

        let bytes = save_pdf(&mut doc);
        let len = bytes.len() as u64;

        let mut rgba = Vec::new();
        let report = crate::scan_cleanup_pdf::viewer::images::decode_page_image(
            bytes.as_slice(),
            len,
            br#"{"pageNumber":1,"resource":"Im0"}"#,
            &mut rgba,
        )
        .unwrap();
        assert!(matches!(
            report,
            crate::scan_cleanup_pdf::viewer::images::DecodePageImageReport::Decoded {
                width: 2,
                height: 1,
                ..
            }
        ));
        assert_eq!(rgba, vec![1, 2, 3, 255, 250, 240, 230, 255]);

        // Pages 2 (/Annots) and 3 (knockout /Group) decline without loading the image.
        for page_num in [2u32, 3u32] {
            let (declined_pdf, _) =
                load_viewer_image_source(bytes.as_slice(), len, page_num, b"Im0").unwrap();
            assert!(!declined_pdf.document.objects.contains_key(&img));
            let mut declined_rgba = Vec::new();
            let declined_report = crate::scan_cleanup_pdf::viewer::images::decode_page_image(
                bytes.as_slice(),
                len,
                format!(r#"{{"pageNumber":{page_num},"resource":"Im0"}}"#).as_bytes(),
                &mut declined_rgba,
            )
            .unwrap();
            assert!(matches!(
                declined_report,
                crate::scan_cleanup_pdf::viewer::images::DecodePageImageReport::Unsupported { .. }
            ));
            assert!(declined_rgba.is_empty());
        }
    }

    #[test]
    fn range_cache_coalesces_small_island_gaps_and_reuses_copy_range_prefixes() {
        use crate::pdf_source::range_cache::{
            RangeCacheSource, RANGE_CACHE_MAX_BYTES, RANGE_CACHE_MAX_SPANS,
        };

        let payload: Vec<u8> = (0..(128 * 1024))
            .map(|i| ((i * 53 + 11) & 0xff) as u8)
            .collect();
        let rec = RecordingSource::new(&payload);
        let cached = RangeCacheSource::new(&rec);

        // Prime a tiny 64-byte interior span (simulating an `endstream` probe).
        let mut probe = vec![0u8; 64];
        cached.read_at(2048, &mut probe).unwrap();
        assert_eq!(probe, payload[2048..2112]);
        assert_eq!(rec.read_count(), 1);

        // Reading [1024..5120) must coalesce over the 64-byte island in 1 host read
        // instead of splitting into 2 round-trips, and never read outside [1024..5120).
        let mut win = vec![0u8; 4096];
        cached.read_at(1024, &mut win).unwrap();
        assert_eq!(win, payload[1024..5120]);
        assert_eq!(rec.read_count(), 2);
        assert!(!rec.overlaps(0, 1024));
        assert!(!rec.overlaps(5120, payload.len() as u64));

        // copy_range fully inside cached [1024..5120): 0 host reads.
        let mut copied = Vec::new();
        cached.copy_range(1500, 2000, &mut copied).unwrap();
        assert_eq!(copied, payload[1500..3500]);
        assert_eq!(rec.read_count(), 2);

        // copy_range starting inside cached [1024..5120) and extending to 12000:
        // writes cached prefix [2000..5120) and reads only uncovered tail [5120..12000).
        let bytes_before = rec.total_bytes_read();
        let mut partial = Vec::new();
        cached.copy_range(2000, 10_000, &mut partial).unwrap();
        assert_eq!(partial, payload[2000..12_000]);
        assert_eq!(rec.read_count(), 3);
        assert_eq!(rec.total_bytes_read() - bytes_before, 12_000 - 5120);

        // Bounds remain strictly enforced.
        assert!(cached.cached_bytes() <= RANGE_CACHE_MAX_BYTES);
        assert!(cached.cached_spans() <= RANGE_CACHE_MAX_SPANS);
    }

    #[test]
    fn viewer_text_skips_font_programs_image_aux_and_shadowed_resources_and_op54_op55_are_request_scoped(
    ) {
        let mut doc = Document::with_version("1.7");
        let root_pages = doc.new_object_id();

        let font_file_marker = b"FONT_FILE_SECRET_PAYLOAD_0123456789";
        let mut ff_bytes = vec![b'F'; 16 * 1024];
        ff_bytes[8 * 1024..8 * 1024 + font_file_marker.len()].copy_from_slice(font_file_marker);
        let font_file = doc.add_object(Stream::new(dictionary! { "Length1" => 16384 }, ff_bytes));
        let font_desc = doc.add_object(dictionary! {
            "Type" => "FontDescriptor",
            "FontName" => "TestEmbedded",
            "Flags" => 32,
            "Ascent" => 750,
            "Descent" => -200,
            "FontBBox" => vec![0.into(), (-200).into(), 1000.into(), 800.into()],
            "FontFile2" => font_file,
        });
        let font = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "TrueType",
            "BaseFont" => "TestEmbedded",
            "FirstChar" => 32,
            "LastChar" => 126,
            "Widths" => vec![Object::Integer(500); 95],
            "Encoding" => "WinAnsiEncoding",
            "FontDescriptor" => font_desc,
        });

        let smask_marker = b"IMAGE_SMASK_SECRET_PAYLOAD_987654321";
        let mut smask_bytes = vec![b'S'; 16 * 1024];
        smask_bytes[8 * 1024..8 * 1024 + smask_marker.len()].copy_from_slice(smask_marker);
        let smask = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 8,
                "Height" => 8,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            smask_bytes,
        ));
        let icc_marker = b"ICC_PROFILE_SECRET_PAYLOAD_ABCDEFGH";
        let mut icc_bytes = vec![b'I'; 16 * 1024];
        icc_bytes[8 * 1024..8 * 1024 + icc_marker.len()].copy_from_slice(icc_marker);
        let icc = doc.add_object(Stream::new(
            dictionary! { "N" => 3, "Alternate" => "DeviceRGB" },
            icc_bytes,
        ));
        let img = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 8,
                "Height" => 8,
                "ColorSpace" => vec![Object::Name(b"ICCBased".to_vec()), Object::Reference(icc)],
                "BitsPerComponent" => 8,
                "SMask" => smask,
            },
            vec![0x11u8; 16 * 1024],
        ));

        let shadowed_marker = b"SHADOWED_ANCESTOR_RES_SECRET_XYZ";
        let mut shadowed_bytes = vec![b'X'; 16 * 1024];
        shadowed_bytes[8 * 1024..8 * 1024 + shadowed_marker.len()].copy_from_slice(shadowed_marker);
        let shadowed_stream = doc.add_object(Stream::new(Dictionary::new(), shadowed_bytes));
        let shadowed_res = doc.add_object(dictionary! {
            "XObject" => dictionary! { "Unused" => shadowed_stream },
        });

        let annot_marker = b"ANNOT_SECRET_WHEN_DISABLED";
        let annot = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "Rect" => vec![10.into(), 10.into(), 40.into(), 40.into()],
            "Contents" => Object::string_literal(annot_marker.to_vec()),
        });
        let annots_arr = doc.add_object(Object::Array(vec![Object::Reference(annot)]));

        let content = doc.add_object(Stream::new(
            Dictionary::new(),
            b"q 64 0 0 64 0 0 cm /Im0 Do Q BT /F1 12 Tf 72 720 Td (Hello sparse text) Tj ET"
                .to_vec(),
        ));
        let page_res = doc.add_object(dictionary! {
            "Font" => dictionary! { "F1" => font },
            "XObject" => dictionary! { "Im0" => img },
        });
        let page1 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => content,
            "Resources" => page_res,
            "Annots" => annots_arr,
        });
        let _tail_spacer = doc.add_object(Stream::new(Dictionary::new(), vec![b' '; 72 * 1024]));
        doc.set_object(
            root_pages,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page1)],
                "Count" => 1,
                "Resources" => shadowed_res,
            },
        );
        let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root_pages });
        doc.trailer.set("Root", cat);

        let bytes = save_pdf(&mut doc);
        let len = bytes.len() as u64;

        let ff_pos = find_subslice(&bytes, font_file_marker).unwrap() as u64;
        let smask_pos = find_subslice(&bytes, smask_marker).unwrap() as u64;
        let icc_pos = find_subslice(&bytes, icc_marker).unwrap() as u64;
        let shadowed_pos = find_subslice(&bytes, shadowed_marker).unwrap() as u64;

        let (text_pdf, text_page_id) =
            load_viewer_page_text_source(bytes.as_slice(), len, 1, false).unwrap();
        assert_eq!(text_page_id, page1);
        assert!(!text_pdf.document.objects.contains_key(&font_file));
        assert!(!text_pdf.document.objects.contains_key(&smask));
        assert!(!text_pdf.document.objects.contains_key(&icc));
        assert!(!text_pdf.document.objects.contains_key(&shadowed_res));
        assert!(!text_pdf.document.objects.contains_key(&annots_arr));
        assert!(!text_pdf.document.objects.contains_key(&annot));

        let rec_text = RecordingSource::new(&bytes);
        let text_out = read_viewer_data(
            &rec_text,
            len,
            br#"{"kind":"text","pageNumber":1,"options":{}}"#,
        )
        .unwrap();
        let text_json: serde_json::Value = serde_json::from_slice(&text_out).unwrap();
        assert_eq!(text_json["kind"], "text");
        assert_eq!(text_json["content"]["items"][0]["str"], "Hello sparse text");
        assert!(!rec_text.overlaps(ff_pos, ff_pos + font_file_marker.len() as u64));
        assert!(!rec_text.overlaps(smask_pos, smask_pos + smask_marker.len() as u64));
        assert!(!rec_text.overlaps(icc_pos, icc_pos + icc_marker.len() as u64));
        assert!(!rec_text.overlaps(shadowed_pos, shadowed_pos + shadowed_marker.len() as u64));

        // Request-scoped isolation: a second op54 call performs its own fresh host reads.
        let rec_doc1 = RecordingSource::new(&bytes);
        let doc1 = read_viewer_data(&rec_doc1, len, br#"{"kind":"document"}"#).unwrap();
        let rec_doc2 = RecordingSource::new(&bytes);
        let doc2 = read_viewer_data(&rec_doc2, len, br#"{"kind":"document"}"#).unwrap();
        assert_eq!(doc1, doc2);
        assert_eq!(rec_doc1.read_count(), rec_doc2.read_count());
        assert!(rec_doc2.read_count() > 0);
        assert!(
            rec_doc1.read_count() <= 4,
            "cached document query should need at most 4 reads, got {}",
            rec_doc1.read_count()
        );

        let rec_slice = RecordingSource::new(&bytes);
        let slice_bytes =
            read_viewer_slice(&rec_slice, len, 1, br#"{"intent":"display"}"#).unwrap();
        let slice_doc = Document::load_mem(&slice_bytes).unwrap();
        assert_eq!(slice_doc.get_pages().len(), 1);
        assert!(
            !rec_slice.overlaps(shadowed_pos, shadowed_pos + shadowed_marker.len() as u64),
            "op55 must not read shadowed ancestor resources"
        );
    }

    fn build_xref_compat_pdf(
        overrides: &[(u32, u16, Option<u64>, &str)],
        root_ref: &str,
        xref_stream: bool,
        xref_header: Option<&str>,
    ) -> Vec<u8> {
        let mut objects: BTreeMap<u32, (u16, Option<u64>, &str)> = BTreeMap::from([
            (1, (0, None, "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj")),
            (2, (0, None, "2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj")),
            (
                3,
                (
                    0,
                    None,
                    "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj",
                ),
            ),
            (4, (0, None, "4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj")),
            (
                5,
                (
                    0,
                    None,
                    "5 0 obj\n<< /Length 35 >>\nstream\nBT /F1 12 Tf 10 50 Td (Hello) Tj ET\nendstream\nendobj",
                ),
            ),
        ]);
        for &(num, gen, off, raw) in overrides {
            objects.insert(num, (gen, off, raw));
        }
        let mut pdf = b"%PDF-1.7\n".to_vec();
        let mut offsets: BTreeMap<u32, (u64, u16)> = BTreeMap::new();
        let max_num = *objects.keys().max().unwrap_or(&0);
        for (&num, &(gen, override_off, raw)) in &objects {
            offsets.insert(num, (override_off.unwrap_or(pdf.len() as u64), gen));
            pdf.extend_from_slice(raw.as_bytes());
            pdf.push(b'\n');
        }
        let xref_offset = pdf.len() as u64;
        if !xref_stream {
            pdf.extend_from_slice(
                format!("xref\n0 {}\n0000000000 65535 f \n", max_num + 1).as_bytes(),
            );
            for num in 1..=max_num {
                if let Some(&(off, gen)) = offsets.get(&num) {
                    pdf.extend_from_slice(format!("{off:010} {gen:05} n \n").as_bytes());
                } else {
                    pdf.extend_from_slice(b"0000000000 65535 f \n");
                }
            }
            pdf.extend_from_slice(
                format!(
                    "trailer\n<< /Size {} /Root {root_ref} >>\nstartxref\n{xref_offset}\n%%EOF\n",
                    max_num + 1
                )
                .as_bytes(),
            );
        } else {
            let xref_num = max_num + 1;
            let size = xref_num + 1;
            let mut rows = Vec::with_capacity((size as usize) * 7);
            for num in 0..size {
                let (kind, off, gen) = if num == xref_num {
                    (1_u8, xref_offset as u32, 0_u16)
                } else if let Some(&(off, gen)) = offsets.get(&num) {
                    (1, off as u32, gen)
                } else {
                    (0, 0, 65535)
                };
                rows.push(kind);
                rows.extend_from_slice(&off.to_be_bytes());
                rows.extend_from_slice(&gen.to_be_bytes());
            }
            let header = xref_header
                .map(str::to_string)
                .unwrap_or_else(|| format!("{xref_num} 0 obj"));
            pdf.extend_from_slice(
                format!(
                    "{header}\n<< /Type /XRef /Size {size} /W [1 4 2] /Root {root_ref} /Length {} >>\nstream\n",
                    rows.len()
                )
                .as_bytes(),
            );
            pdf.extend_from_slice(&rows);
            pdf.extend_from_slice(
                format!("\nendstream\nendobj\nstartxref\n{xref_offset}\n%%EOF\n").as_bytes(),
            );
        }
        pdf
    }

    fn assert_viewer_reads_hello(pdf: &[u8], label: &str) {
        let len = pdf.len() as u64;
        let query = |req: &[u8]| -> serde_json::Value {
            let raw = read_viewer_data(pdf, len, req).unwrap_or_else(|e| {
                panic!("{label}: op54 {} failed: {e}", String::from_utf8_lossy(req))
            });
            serde_json::from_slice(&raw).unwrap()
        };
        assert_eq!(
            query(br#"{"kind":"document"}"#)["pageCount"],
            1,
            "{label}: pageCount"
        );
        assert_eq!(
            query(br#"{"kind":"page","pageNumber":1}"#)["view"],
            serde_json::json!([0.0, 0.0, 200.0, 100.0]),
            "{label}: view"
        );
        assert_eq!(
            query(br#"{"kind":"text","pageNumber":1,"options":{"includeMarkedContent":false,"disableNormalization":false,"includeAnnotationText":false}}"#)
                ["content"]["items"][0]["str"],
            "Hello",
            "{label}: text"
        );
        assert_eq!(
            query(br#"{"kind":"annotations","pageNumber":1,"intent":"display"}"#)["kind"],
            "annotations",
            "{label}: annotations"
        );
        let slice = read_viewer_slice(pdf, len, 1, br#"{"intent":"display"}"#)
            .unwrap_or_else(|e| panic!("{label}: op55 slice failed: {e}"));
        assert_eq!(
            Document::load_mem(&slice).unwrap().get_pages().len(),
            1,
            "{label}: slice"
        );
    }

    fn assert_non_viewer_paths_reject(pdf: &[u8], label: &str) {
        let len = pdf.len() as u64;
        assert!(SourcePdf::open(pdf, len).is_err(), "{label}: open");
        assert!(
            SourcePdf::open_plaintext(pdf, len).is_err(),
            "{label}: open_plaintext"
        );
        assert!(
            SourcePdf::open_append_base(pdf, len).is_err(),
            "{label}: open_append_base"
        );
        assert!(
            SourcePdf::open_strict_verify(pdf, len).is_err(),
            "{label}: open_strict_verify"
        );
        assert!(
            SourcePdf::open_conformance(pdf, len).is_err(),
            "{label}: open_conformance"
        );
        assert!(
            ScanCleanupSourceSession::open(pdf, len)
                .and_then(|mut s| s.ensure_pages_loaded(&[1]).map(|_| ()))
                .is_err(),
            "{label}: ScanCleanupSourceSession"
        );
        assert!(
            load_viewer_page_source(pdf, len, 1).is_err(),
            "{label}: op52"
        );
    }

    #[test]
    fn viewer_only_recovers_classic_xref_pointers_one_byte_late() {
        let mut pdf = build_xref_compat_pdf(&[], "1 0 R", false, None);
        let xref = find_subslice(&pdf, b"\nxref\n").unwrap() + 1;
        let digits = find_subslice(&pdf, b"startxref\n").unwrap() + b"startxref\n".len();
        pdf.truncate(digits);
        let shifted = |shift: usize, before: u8| {
            let mut bytes = pdf.clone();
            bytes[xref - 1] = before;
            bytes.extend_from_slice(format!("{}\n%%EOF\n", xref + shift).as_bytes());
            bytes
        };
        let valid = shifted(1, b'\n');
        assert_viewer_reads_hello(&valid, "terminal xref one byte late");
        assert_non_viewer_paths_reject(&valid, "terminal xref one byte late");
        // An incremental revision may repeat the same misplaced pointer in /Prev.
        let mut updated = valid.clone();
        let newest = updated.len();
        updated.extend_from_slice(format!(
            "xref\n0 1\n0000000000 65535 f \ntrailer\n<< /Size 6 /Root 1 0 R /Prev {} >>\nstartxref\n{}\n%%EOF\n",
            xref + 1, newest + 1
        ).as_bytes());
        assert_viewer_reads_hello(&updated, "both classic tables one byte late");
        assert_non_viewer_paths_reject(&updated, "both classic tables one byte late");
        // A missing byte before the first object shifts every in-use entry too.
        let shift_entries = |mut bytes: Vec<u8>| {
            let first = find_subslice(&bytes, b"0000000000 65535 f \n").unwrap() + 20;
            for row in bytes[first..first + 5 * 20].chunks_exact_mut(20) {
                let offset = std::str::from_utf8(&row[..10])
                    .unwrap()
                    .parse::<u64>()
                    .unwrap();
                row[..10].copy_from_slice(format!("{:010}", offset + 1).as_bytes());
            }
            bytes
        };
        let displaced = shift_entries(updated);
        assert_viewer_reads_hello(&displaced, "both tables and objects one byte late");
        assert_non_viewer_paths_reject(&displaced, "both tables and objects one byte late");
        // Older tables can have both exact and late object entries even
        // when the pointer to the table itself is correct.
        let mut mixed = shift_entries(shifted(0, b'\n'));
        let second = find_subslice(&mixed, b"0000000000 65535 f \n").unwrap() + 40;
        mixed[second..second + 10].copy_from_slice(&valid[second..second + 10]);
        assert_viewer_reads_hello(&mixed, "mixed aligned and displaced objects");
        assert_non_viewer_paths_reject(&mixed, "mixed aligned and displaced objects");
        let mut wrong_generation = displaced.clone();
        let header = find_subslice(&wrong_generation, b"1 0 obj").unwrap();
        wrong_generation[header + 2] = b'1';
        let mut wrong_number = displaced;
        wrong_number[header] = b'2';
        for bad in [
            shifted(2, b'\n'),
            shifted(1, b'%'),
            build_xref_compat_pdf(
                &[(
                    1,
                    0,
                    Some(10),
                    "11 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj",
                )],
                "1 0 R",
                false,
                None,
            ),
            wrong_generation,
            wrong_number,
        ] {
            let len = bad.len() as u64;
            assert!(read_viewer_data(bad.as_slice(), len, br#"{"kind":"document"}"#).is_err());
            assert!(read_viewer_slice(bad.as_slice(), len, 1, br#"{"intent":"display"}"#).is_err());
        }
    }

    #[test]
    fn op54_op55_viewer_xref_tolerance_accepts_bounded_cases_and_preserves_strict_paths() {
        let pad = " ".repeat(4093);
        let boundary_glued = format!("{pad}6 0 obj35\nendobj");
        let boundary_empty = format!("{pad}7 0 obj\nendobj");

        // Incremental update: rev 2 zeroes obj 6, shadowing rev 1's [0 0 50 50] CropBox.
        let mut shadowed = build_xref_compat_pdf(
            &[
                (3, 0, None, "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /CropBox 6 0 R /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj"),
                (6, 0, None, "6 0 obj\n[0 0 50 50]\nendobj"),
            ],
            "1 0 R",
            false,
            None,
        );
        let prev_xref = find_subslice(&shadowed, b"\nxref\n").unwrap() + 1;
        let rev2_xref = shadowed.len();
        shadowed.extend_from_slice(
            format!("xref\n6 1\n0000000000 00000 n \ntrailer\n<< /Size 7 /Root 1 0 R /Prev {prev_xref} >>\nstartxref\n{rev2_xref}\n%%EOF\n").as_bytes(),
        );

        let mut wide_free = shadowed.clone();
        let row = find_subslice(&wide_free[rev2_xref..], b"00000 n ").unwrap() + rev2_xref;
        wide_free[row..row + 5].copy_from_slice(b"99999");

        let tolerant_cases: Vec<(&str, Vec<u8>)> = vec![
            ("zero-offset-ignores-unused-generation", wide_free),
            (
                "plus-header-and-xref-stream",
                build_xref_compat_pdf(
                    &[
                        (2, 0, None, "2 0 obj\n<< /Type /Pages /Kids [3 1 R] /Count 1 >>\nendobj"),
                        (3, 1, None, "+3 +1 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj"),
                    ],
                    "1 0 R",
                    true,
                    Some("+6 +0 obj"),
                ),
            ),
            (
                "empty-indirect-object",
                build_xref_compat_pdf(
                    &[
                        (3, 0, None, "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /CropBox 6 0 R /Annots 7 0 R /Resources << /Font << /F1 4 0 R >> /ExtGState 6 0 R >> /Contents 5 0 R >>\nendobj"),
                        (6, 0, None, "6 0 obj\nendobj"),
                        (7, 0, None, "7 0 obj % empty\n endobj"),
                    ],
                    "1 0 R",
                    false,
                    None,
                ),
            ),
            (
                "glued-obj-integer",
                build_xref_compat_pdf(
                    &[
                        (3, 0, None, "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Rotate 7 0 R /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj"),
                        (5, 0, None, "5 0 obj\n<< /Length 6 0 R >>\nstream\nBT /F1 12 Tf 10 50 Td (Hello) Tj ET\nendstream\nendobj"),
                        (6, 0, None, "6 0 obj35\nendobj"),
                        (7, 0, None, "7 0 obj+0\nendobj"),
                    ],
                    "1 0 R",
                    false,
                    None,
                ),
            ),
            (
                "zero-offset-classic-xref",
                build_xref_compat_pdf(
                    &[
                        (3, 0, None, "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /CropBox 6 0 R /Annots 6 0 R /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj"),
                        (6, 0, Some(0), "6 0 obj\n[0 0 200 100]\nendobj"),
                    ],
                    "1 0 R",
                    false,
                    None,
                ),
            ),
            (
                "zero-offset-xref-stream",
                build_xref_compat_pdf(
                    &[
                        (3, 0, None, "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /CropBox 6 0 R /Annots 6 0 R /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj"),
                        (6, 0, Some(0), "6 0 obj\n[0 0 200 100]\nendobj"),
                    ],
                    "1 0 R",
                    true,
                    None,
                ),
            ),
            (
                "window-boundary-glued-and-empty",
                build_xref_compat_pdf(
                    &[
                        (3, 0, None, "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /CropBox 7 0 R /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj"),
                        (5, 0, None, "5 0 obj\n<< /Length 6 0 R >>\nstream\nBT /F1 12 Tf 10 50 Td (Hello) Tj ET\nendstream\nendobj"),
                        (6, 0, None, &boundary_glued),
                        (7, 0, None, &boundary_empty),
                    ],
                    "1 0 R",
                    false,
                    None,
                ),
            ),
            ("zero-offset-shadows-older-revision", shadowed),
        ];

        for (label, pdf) in &tolerant_cases {
            assert_viewer_reads_hello(pdf, label);
            assert_non_viewer_paths_reject(pdf, label);
        }

        // Baseline control: leading whitespace/comments and nonzero generations remain supported.
        let baseline = build_xref_compat_pdf(
            &[
                (1, 2, None, "   % c\r\n1 2 obj\n<< /Type /Catalog /Pages 2 3 R >>\nendobj"),
                (2, 3, None, "\t\x0c 2 3 obj\n<< /Type /Pages /Kids [3 4 R] /Count 1 >>\nendobj"),
                (3, 4, None, "   \n3 % c\n 4 obj<< /Type /Page /Parent 2 3 R /MediaBox [0 0 200 100] /Resources << /Font << /F1 4 5 R >> >> /Contents 5 6 R >>\nendobj"),
                (4, 5, None, "4 5 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj"),
                (5, 6, None, "   5 6 obj\n<< /Length 35 >>\nstream\nBT /F1 12 Tf 10 50 Td (Hello) Tj ET\nendstream\nendobj"),
            ],
            "1 2 R",
            false,
            None,
        );
        assert_viewer_reads_hello(&baseline, "leading-ws-and-nonzero-gen");
    }

    #[test]
    fn op54_op55_viewer_xref_tolerance_rejects_mismatches_malformed_glued_and_limits() {
        let classic =
            |ov: &[(u32, u16, Option<u64>, &str)]| build_xref_compat_pdf(ov, "1 0 R", false, None);
        let page_crop6 =
            "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /CropBox 6 0 R >>\nendobj";
        let page_rot6 =
            "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Rotate 6 0 R >>\nendobj";
        let page_min = "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] >>";
        let page_header =
            |hdr: &str| classic(&[(3, 0, None, &format!("{hdr}\n{page_min}\nendobj"))]);

        let mut wide_live = classic(&[]);
        let row = find_subslice(&wide_live, b"00000 n ").unwrap();
        wide_live[row..row + 5].copy_from_slice(b"99999");

        let must_fail: Vec<(&str, Vec<u8>)> = vec![
            ("nonzero-offset-invalid-generation", wide_live),
            ("obj-num-mismatch-plus", page_header("+99 0 obj")),
            (
                "obj-num-mismatch-empty",
                classic(&[(3, 0, None, page_crop6), (6, 0, None, "99 0 obj\nendobj")]),
            ),
            (
                "obj-num-mismatch-glued",
                classic(&[(3, 0, None, page_rot6), (6, 0, None, "99 0 obj0\nendobj")]),
            ),
            ("gen-mismatch-plus", page_header("3 +1 obj")),
            (
                "glued-obj-null",
                classic(&[
                    (3, 0, None, page_crop6),
                    (6, 0, None, "6 0 objnull\nendobj"),
                ]),
            ),
            (
                "glued-obj-trailing-junk",
                classic(&[
                    (3, 0, None, page_rot6),
                    (6, 0, None, "6 0 obj0junk\nendobj"),
                ]),
            ),
            (
                "glued-obj-trailing-delimiter",
                classic(&[
                    (3, 0, None, page_rot6),
                    (6, 0, None, "6 0 obj0/Foo\nendobj"),
                ]),
            ),
            (
                "glued-obj-trailing-ref",
                classic(&[
                    (3, 0, None, page_rot6),
                    (6, 0, None, "6 0 obj0 0 R\nendobj"),
                ]),
            ),
            (
                "glued-obj-missing-endobj",
                classic(&[(3, 0, None, page_rot6), (6, 0, None, "6 0 obj0")]),
            ),
            ("double-plus-header", page_header("++3 0 obj")),
            ("glued-gen-obj", page_header("3 0obj")),
            ("non-ws-displaced-offset", page_header("xyz 3 0 obj")),
            (
                "empty-obj-required-page",
                classic(&[(3, 0, None, "3 0 obj\nendobj")]),
            ),
            (
                "zero-offset-required-root",
                classic(&[(
                    1,
                    0,
                    Some(0),
                    "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj",
                )]),
            ),
            (
                "zero-offset-required-page",
                classic(&[(3, 0, Some(0), &format!("3 0 obj\n{page_min}\nendobj"))]),
            ),
            (
                "fixture-generation-collision",
                include_bytes!("../../tests/fixtures/page-engine/generation-collision.pdf")
                    .to_vec(),
            ),
            (
                "fixture-width-1-9-2-ceiling",
                include_bytes!("../../tests/fixtures/ws08c/width-1-9-2.pdf").to_vec(),
            ),
        ];

        for (label, pdf) in &must_fail {
            let len = pdf.len() as u64;
            assert!(
                read_viewer_data(pdf.as_slice(), len, br#"{"kind":"page","pageNumber":1}"#)
                    .is_err(),
                "{label}: op54 page must fail closed"
            );
            assert!(
                read_viewer_slice(pdf.as_slice(), len, 1, br#"{"intent":"display"}"#).is_err(),
                "{label}: op55 slice must fail closed"
            );
        }
    }
}
