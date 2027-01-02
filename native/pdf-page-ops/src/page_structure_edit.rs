use super::*;
use crate::internal_destinations::{
    collect_remapped_name_tree_dests, collect_remapped_outline, deref_local, deref_local_with_id,
    remap_action_root, remap_open_action, NamedDestinations,
};
use crate::resource_pruning::{objects_reached_by_pages, prune_removed_page_resources};

mod attachments;
pub(crate) use attachments::restore_attachments;
#[cfg(not(target_family = "wasm"))]
pub(crate) use attachments::{listed_attachments, write_attachment};
mod calculation;
mod form_actions;

/// The largest calculation script that is read to follow renamed fields.
const MAX_CALCULATION_SCRIPT_BYTES: usize = 1 << 20;

#[derive(Clone, Copy)]
pub(crate) struct PageCloneSource {
    pub(crate) document_index: usize,
    pub(crate) page_id: ObjectId,
}

pub(crate) struct PageCloneContext<'a> {
    pub(crate) sources: Vec<&'a Document>,
    source_reals: Vec<Option<&'a HashMap<ObjectId, RealSpellings>>>,
    inherited_pages: Vec<Option<crate::page_geometry::PageTreeInheritedMap>>,
    geometry_caches: Vec<crate::page_geometry::PageGeometryCache>,
    pub(crate) target: Document,
    pub(crate) pages_id: ObjectId,
    pub(crate) object_map: HashMap<(usize, ObjectId), ObjectId>,
    retained_pages: Vec<HashMap<ObjectId, ObjectId>>,
    named_destinations: Vec<NamedDestinations<'a>>,
    completed_pages: HashSet<(usize, ObjectId)>,
    pending_objects: Vec<(usize, ObjectId, ObjectId)>,
}

pub(crate) fn validate_browser_page_numbers(
    pages: &[u32],
    label: &str,
    document_page_count: u32,
    require_unique: bool,
    require_permutation: bool,
) -> Result<HashSet<u32>> {
    if pages.is_empty() {
        return Err(format!("{label}: must be a non-empty array of page numbers").into());
    }

    let mut page_set = HashSet::new();
    for page in pages {
        if *page == 0 {
            return Err(format!("{label}: invalid page number {page}").into());
        }
        if *page > document_page_count {
            return Err(format!(
                "{label}: page number {page} is out of range 1-{document_page_count}"
            )
            .into());
        }
        if require_unique && !page_set.insert(*page) {
            return Err(format!("{label}: duplicate page number {page}").into());
        }
    }

    if require_permutation {
        for page_number in 1..=document_page_count {
            if !page_set.contains(&page_number) {
                return Err(
                    format!("{label}: missing page {page_number} in reorder payload").into(),
                );
            }
        }
    }

    Ok(page_set)
}

/// Options controlling whether document-wide extras stay in an extracted PDF (#3578).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ExtractOptions {
    pub(crate) include_attachments: bool,
    pub(crate) include_metadata: bool,
}

impl Default for ExtractOptions {
    fn default() -> Self {
        Self {
            include_attachments: true,
            include_metadata: true,
        }
    }
}

/// What a page-structure edit does; its first input is the document edited.
#[derive(Clone, Copy)]
pub(crate) enum PageStructureEdit<'a> {
    Delete(&'a [u32]),
    #[cfg(not(target_family = "wasm"))]
    DeleteAndPruneBookmarks(&'a [u32]),
    Extract {
        pages: &'a [u32],
        options: ExtractOptions,
    },
    Reorder(&'a [u32]),
    Insert {
        after_page: u32,
    },
    Merge,
}

#[cfg(test)]
impl<'a> PageStructureEdit<'a> {
    pub(crate) fn extract(pages: &'a [u32]) -> Self {
        Self::Extract {
            pages,
            options: ExtractOptions::default(),
        }
    }
}

/// A page-structure output before it is written: its objects, and for each
/// copied object the source object it copies, whose stream data the writer
/// takes from the source by byte range and whose reals it spells as there.
pub(crate) struct PageSubset {
    pub(crate) document: Document,
    origins: HashMap<ObjectId, (usize, ObjectId)>,
    inherited_pages: Vec<Option<crate::page_geometry::PageTreeInheritedMap>>,
    #[cfg_attr(not(any(test, target_arch = "wasm32")), allow(dead_code))]
    pub(crate) page_count: u32,
    /// The inputs whose list of attached files could not be read in full.
    pub(crate) damaged_attachments: Vec<usize>,
    pub disabled_actions: Vec<DisabledAction>,
}

impl PageSubset {
    pub(crate) fn write<S: ByteSource, W: Write>(
        &self,
        sources: &[SourcePdf<S>],
        output: W,
    ) -> Result<W> {
        write_like_sources(
            &self.document,
            packs_objects(sources.iter().map(|source| &source.document)),
            |id| self.raw(sources, id),
            |id, path, value| self.spelling(sources, id, path, value),
            output,
        )
    }

    /// Checks the `len` bytes `write` wrote to `output`; see `verify_written`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn verify<S: ByteSource, O: ByteSource>(
        &self,
        sources: &[SourcePdf<S>],
        output: &O,
        len: u64,
    ) -> Result<()> {
        let packed = packs_objects(sources.iter().map(|source| &source.document));
        self.verify_with_packing(sources, packed, output, len)
    }

    /// Releases parsed source DOMs and real-number spellings before reopening
    /// the written output for verification, avoiding a third full `Document`
    /// in memory while preserving `SourcePdf` byte ranges for stream checks.
    pub(crate) fn verify_releasing_sources<S: ByteSource, O: ByteSource>(
        &self,
        sources: &mut [SourcePdf<S>],
        output: &O,
        len: u64,
    ) -> Result<()> {
        let packed = packs_objects(sources.iter().map(|source| &source.document));
        for source in sources.iter_mut() {
            source.document = Document::new();
            let _ = source.take_reals();
        }
        self.verify_with_packing(sources, packed, output, len)
    }

    fn verify_with_packing<S: ByteSource, O: ByteSource>(
        &self,
        sources: &[SourcePdf<S>],
        packed: bool,
        output: &O,
        len: u64,
    ) -> Result<()> {
        let cached = evb_pdf_reader::pdf_source::RangeCacheSource::new(output);
        let raw = |id| self.raw(sources, id);
        if packed {
            verify_packed(&self.document, raw, &cached, len)
        } else {
            verify_written(&self.document, raw, &cached, len)
        }
    }

    /// The source range of a copied stream.
    pub(crate) fn raw<'a, S: ByteSource>(
        &self,
        sources: &'a [SourcePdf<S>],
        id: ObjectId,
    ) -> Option<(&'a S, u64, u64)> {
        let (index, source_id) = self.origins.get(&id)?;
        sources.get(*index)?.stream_range(*source_id)
    }

    /// How the source spelled the real at `path` of output object `id`. A
    /// page's inherited property is spelled where the page inherits it from.
    fn spelling<'a, S: ByteSource>(
        &self,
        sources: &'a [SourcePdf<S>],
        id: ObjectId,
        path: &[u8],
        value: f32,
    ) -> Option<&'a str> {
        let (index, id) = *self.origins.get(&id)?;
        let source = sources.get(index)?;
        source.spelling(id, path, value).or_else(|| {
            let key = path_first_key(path).filter(|key| INHERITABLE_PAGE_KEYS.contains(key))?;
            let owner = match self.inherited_pages.get(index).and_then(|map| map.as_ref()) {
                Some(map) => map.inherited_owner(source, id, key).ok()??,
                None => inherited_owner(source, id, key, None).ok()??,
            };
            source.spelling(owner, path, value)
        })
    }
}

/// Whether a page edit packs its objects into object streams: when a source
/// has a cross-reference stream, which needs PDF 1.5 as object streams do.
/// Without one the output keeps its loose objects and classic table, as
/// PDF/A-1 and older readers require.
pub(crate) fn packs_objects<'a>(sources: impl IntoIterator<Item = &'a Document>) -> bool {
    sources.into_iter().any(|source| {
        matches!(
            source.reference_table.cross_reference_type,
            lopdf::xref::XrefType::CrossReferenceStream
        )
    })
}

/// Writes a page edit's output, packed or classic; see `write_document`.
pub(crate) fn write_like_sources<'a, 's, S: ByteSource + 'a, W: Write>(
    document: &Document,
    packed: bool,
    raw: impl Fn(ObjectId) -> Option<(&'a S, u64, u64)>,
    spelling: impl Fn(ObjectId, &[u8], f32) -> Option<&'s str>,
    output: W,
) -> Result<W> {
    if packed {
        crate::structure::write_packed_document(document, raw, spelling, output)
    } else {
        write_document(document, raw, spelling, output)
    }
}

/// `verify_written` for packed output: reopens it, and checks that every
/// object of `document` is there and as a stream begins and ends with the
/// bytes it was written from, and that no reference or page was lost.
fn verify_packed<'a, S: ByteSource + 'a, O: ByteSource>(
    document: &Document,
    raw: impl Fn(ObjectId) -> Option<(&'a S, u64, u64)>,
    output: &O,
    len: u64,
) -> Result<()> {
    let mut end = [0; 6];
    let end_at = len
        .checked_sub(6)
        .ok_or_else(|| corrupt("The written PDF is empty"))?;
    output.read_at(end_at, &mut end).map_err(io_domain_error)?;
    if end != *b"%%EOF\n" {
        return Err(corrupt("The written PDF does not end with %%EOF"));
    }
    let written = SourcePdf::open_strict_verify(output, len)?;
    for (id, object) in &document.objects {
        if !written
            .document
            .objects
            .get(id)
            .is_some_and(|found| std::mem::discriminant(found) == std::mem::discriminant(object))
        {
            return Err(corrupt(format!(
                "The written PDF lacks object {} {}",
                id.0, id.1
            )));
        }
        let Object::Stream(stream) = object else {
            continue;
        };
        let same = match (written.stream_range(*id), raw(*id)) {
            (Some(copy), Some(source)) if stream.content.is_empty() => same_ends(copy, source),
            (Some(copy), _) => {
                let content = stream.content.as_slice();
                same_ends(copy, (content, 0, content.len() as u64))
            }
            (None, _) => Ok(false),
        };
        if !same.map_err(io_domain_error)? {
            return Err(corrupt(format!(
                "Written stream {} differs from its source",
                id.0
            )));
        }
    }
    let written = written.document;
    let mut pending = Vec::new();
    let mut reached = HashSet::new();
    collect_references(&written.trailer, &mut pending);
    while let Some(id) = pending.pop() {
        if reached.insert(id) {
            let object = written.objects.get(&id).ok_or_else(|| {
                corrupt(format!(
                    "Written reference {} {} R resolves to nothing",
                    id.0, id.1
                ))
            })?;
            collect_object_references(object, &mut pending);
        }
    }
    let pages = written.get_pages();
    if pages.len() != document.get_pages().len() {
        return Err(corrupt("The written page tree lost pages"));
    }
    for page in pages.into_values() {
        let parent = written.get_dictionary(page)?.get(b"Parent")?;
        written.get_dictionary(parent.as_reference()?)?;
        for key in [b"MediaBox".as_slice(), b"Resources"] {
            resolve_inherited_object(&written, page, key)?
                .ok_or_else(|| corrupt("A written page lacks its media box or resources"))?;
        }
    }
    Ok(())
}

/// Whether two byte ranges have one length and the same first and last bytes.
fn same_ends<A: ByteSource + ?Sized, B: ByteSource + ?Sized>(
    (a, a_start, a_len): (&A, u64, u64),
    (b, b_start, b_len): (&B, u64, u64),
) -> std::io::Result<bool> {
    if a_len != b_len {
        return Ok(false);
    }
    let sample = a_len.min(16);
    for at in [0, a_len - sample] {
        let (mut left, mut right) = ([0; 16], [0; 16]);
        a.read_at(a_start + at, &mut left[..sample as usize])?;
        b.read_at(b_start + at, &mut right[..sample as usize])?;
        if left != right {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn edit_page_structure<S: ByteSource>(
    edit: PageStructureEdit,
    sources: &[SourcePdf<S>],
) -> Result<PageSubset> {
    let documents = sources
        .iter()
        .map(|source| &source.document)
        .collect::<Vec<_>>();
    let validated_trees = documents
        .iter()
        .map(|document| PageTreeResolver::validated(*document))
        .collect::<Result<Vec<_>>>()?;
    let source_page_lists = validated_trees
        .iter()
        .map(|tree| {
            tree.validated_pages()
                .expect("validated page tree holds its leaf page list")
        })
        .collect::<Vec<_>>();
    let (&source_pages, other_page_lists) = source_page_lists
        .split_first()
        .ok_or("A page-structure edit needs an input PDF")?;
    let single = |label: &str| {
        if other_page_lists.is_empty() {
            Ok((&sources[..1], &documents[..1], &source_page_lists[..1]))
        } else {
            Err(format!("{label}: takes one input PDF"))
        }
    };
    let page_count = source_pages.len() as u32;
    let selected = |pages: &[u32]| {
        pages
            .iter()
            .map(|page_number| {
                let page_id = page_number
                    .checked_sub(1)
                    .and_then(|index| source_pages.get(index as usize))
                    .copied()
                    .ok_or_else(|| {
                        format!(
                            "Page {page_number} is outside the document page range 1-{page_count}"
                        )
                    })?;
                Ok(PageCloneSource {
                    document_index: 0,
                    page_id,
                })
            })
            .collect::<Result<Vec<_>>>()
    };
    let primary = |page_id: &ObjectId| PageCloneSource {
        document_index: 0,
        page_id: *page_id,
    };
    let delete_pages = |pages: &[u32]| -> Result<PageSubset> {
        let (raw_sources, docs, page_lists) = single("deletePages")?;
        let removed = validate_browser_page_numbers(pages, "deletePages", page_count, true, false)?;
        if removed.len() == source_pages.len() {
            return Err("deletePages: cannot delete every page".into());
        }
        let kept = source_pages
            .iter()
            .enumerate()
            .filter(|(index, _)| !removed.contains(&(*index as u32 + 1)))
            .map(|(_, page_id)| primary(page_id))
            .collect::<Vec<_>>();
        page_subset(raw_sources, docs, page_lists, &kept, edit)
    };
    let mut subset = match edit {
        PageStructureEdit::Delete(pages) => delete_pages(pages)?,
        #[cfg(not(target_family = "wasm"))]
        PageStructureEdit::DeleteAndPruneBookmarks(pages) => delete_pages(pages)?,
        PageStructureEdit::Extract { pages, .. } | PageStructureEdit::Reorder(pages) => {
            let reorder = matches!(edit, PageStructureEdit::Reorder(_));
            let label = if reorder {
                "reorderPages"
            } else {
                "extractPages"
            };
            let (raw_sources, docs, page_lists) = single(label)?;
            validate_browser_page_numbers(pages, label, page_count, true, reorder)?;
            page_subset(raw_sources, docs, page_lists, &selected(pages)?, edit)?
        }
        PageStructureEdit::Insert { after_page } => {
            if other_page_lists.is_empty() {
                return Err("insertPages: missing insertion PDF".into());
            }
            if after_page > page_count {
                return Err("Invalid afterPage".into());
            }
            let (before, after) = source_pages.split_at(after_page as usize);
            let sequence = before
                .iter()
                .map(primary)
                .chain(
                    other_page_lists
                        .iter()
                        .enumerate()
                        .flat_map(|(index, pages)| {
                            pages.iter().map(move |&page_id| PageCloneSource {
                                document_index: index + 1,
                                page_id,
                            })
                        }),
                )
                .chain(after.iter().map(primary))
                .collect::<Vec<_>>();
            page_subset(sources, &documents, &source_page_lists, &sequence, edit)?
        }
        PageStructureEdit::Merge => merge_pages(sources, &documents, &source_page_lists)?,
    };
    assign_page_structure_file_id(
        &mut subset.document,
        edit,
        &sources[0].document,
        subset.page_count,
    )?;
    Ok(subset)
}

/// Extracts a subset of pages from a source whose page tree was already
/// validated, copying only the selected pages and the indirect objects they
/// reach (no catalog metadata, outlines, page labels, or forms). Named
/// destinations anywhere in the copied page/annotation/action graph (including
/// nested `/Next` actions) are resolved through `named_destinations` before
/// discarding the catalog so every in-subset target survives identically.
pub(crate) fn extract_validated_pages_for_overlay(
    source: &Document,
    source_pages: &[ObjectId],
    pages: &[u32],
    named_destinations: &crate::internal_destinations::NamedDestinations<'_>,
) -> Result<PageSubset> {
    let page_count = source_pages.len() as u32;
    validate_browser_page_numbers(pages, "extractPages", page_count, true, false)?;
    let page_sequence = pages
        .iter()
        .map(|page_number| {
            let page_id = page_number
                .checked_sub(1)
                .and_then(|index| source_pages.get(index as usize))
                .copied()
                .ok_or_else(|| {
                    format!("Page {page_number} is outside the document page range 1-{page_count}")
                })?;
            Ok(PageCloneSource {
                document_index: 0,
                page_id,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let mut target = Document::with_version(source.version.as_str());
    let pages_id = target.new_object_id();
    let mut clone_context = PageCloneContext {
        sources: vec![source],
        source_reals: vec![None],
        inherited_pages: vec![None],
        geometry_caches: vec![crate::page_geometry::PageGeometryCache::default()],
        target,
        pages_id,
        object_map: HashMap::new(),
        retained_pages: vec![HashMap::new()],
        named_destinations: vec![NamedDestinations::with_pages(source, source_pages.to_vec())],
        completed_pages: HashSet::new(),
        pending_objects: Vec::new(),
    };
    for page in &page_sequence {
        let out_id = *clone_context
            .object_map
            .entry((page.document_index, page.page_id))
            .or_insert_with(|| clone_context.target.new_object_id());
        clone_context.retained_pages[page.document_index].insert(page.page_id, out_id);
    }
    let page_ids = page_sequence
        .iter()
        .map(|page| clone_context.clone_overlay_page(*page, named_destinations))
        .collect::<Result<Vec<_>>>()?;
    let kids = page_ids
        .iter()
        .copied()
        .map(Object::Reference)
        .collect::<Vec<_>>();
    clone_context.target.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => page_ids.len() as u32,
        }
        .into(),
    );
    let catalog = dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    };
    let catalog_id = clone_context.target.add_object(catalog);
    clone_context.target.trailer.set("Root", catalog_id);
    clone_context.target.prune_objects();
    let origins = clone_context
        .object_map
        .into_iter()
        .map(|(source, target)| (target, source))
        .collect::<HashMap<_, _>>();
    Ok(PageSubset {
        page_count: page_ids.len() as u32,
        origins,
        inherited_pages: clone_context.inherited_pages,
        document: clone_context.target,
        damaged_attachments: Vec::new(),
        disabled_actions: Vec::new(),
    })
}

/// Opens the inputs of a page-structure edit, the edited document first.
/// Damage stays `CorruptXref` only in that document, which the app repairs
/// with qpdf and edits again; another input's damage refuses the request.
pub(crate) fn open_page_structure_sources<S: ByteSource>(
    inputs: impl IntoIterator<Item = Result<(S, u64)>>,
) -> Result<Vec<SourcePdf<S>>> {
    inputs
        .into_iter()
        .enumerate()
        .map(|(index, input)| {
            let (bytes, len) = input?;
            SourcePdf::open(bytes, len).map_err(|error| match error.downcast_ref::<NativeError>() {
                Some(native) if index > 0 && native.code == NativeErrorCode::CorruptXref => {
                    domain_error(NativeErrorCode::InvalidRequest, native.message.clone())
                }
                _ => error,
            })
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum FormAction {
    Calculation,
    Formatting,
    Validation,
    Submit,
    Reset,
    Button,
    Signature,
    Xfa,
    Script,
    Visibility,
    Keystroke,
    Import,
    Field,
    Tags,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
pub struct DisabledAction {
    pub input: usize,
    pub action: FormAction,
}

/// What a merge made.
pub struct Merged {
    pub page_count: u32,
    /// The inputs whose list of attached files could not be read in full.
    pub damaged_attachments: Vec<usize>,
    pub disabled_actions: Vec<DisabledAction>,
}

/// Merges PDF sources in order with full catalog preservation (outlines,
/// AcroForm fields, attached files, optional-content defaults, structure
/// trees, and page labels), matching `FileOperation::MergePages`.
pub fn merge_sources<S: ByteSource, W: Write>(inputs: &[(S, u64)], output: W) -> Result<Merged> {
    let sources = open_page_structure_sources(inputs.iter().map(|(source, len)| {
        Ok((
            evb_pdf_reader::pdf_source::RangeCacheSource::new(source),
            *len,
        ))
    }))?;
    let subset = edit_page_structure(PageStructureEdit::Merge, &sources)?;
    subset
        .write(&sources, std::io::BufWriter::with_capacity(1 << 20, output))?
        .into_inner()
        .map_err(|error| io_domain_error(error.into_error()))?;
    Ok(Merged {
        page_count: subset.page_count,
        damaged_attachments: subset.damaged_attachments,
        disabled_actions: subset.disabled_actions,
    })
}

/// The pages `merge_sources` takes from one input, without reading them.
pub fn merged_pages<S: ByteSource>(source: S, len: u64) -> Result<usize> {
    let source = evb_pdf_reader::pdf_source::RangeCacheSource::new(&source);
    let sources = open_page_structure_sources([Ok((source, len))])?;
    let tree = PageTreeResolver::validated(&sources[0].document)?;
    let pages = tree.validated_pages().filter(|pages| !pages.is_empty());
    Ok(pages.ok_or("The PDF has no pages")?.len())
}

/// Every page of every input in order, each input's outline remapped directly
/// through the shared PDF outline graph builder and appended in source order.
fn merge_pages<S: ByteSource>(
    raw_sources: &[SourcePdf<S>],
    documents: &[&Document],
    source_page_lists: &[&[ObjectId]],
) -> Result<PageSubset> {
    let mut sequence = Vec::new();
    for (document_index, pages) in source_page_lists.iter().enumerate() {
        sequence.extend(pages.iter().map(|&page_id| PageCloneSource {
            document_index,
            page_id,
        }));
    }
    page_subset(
        raw_sources,
        documents,
        source_page_lists,
        &sequence,
        PageStructureEdit::Merge,
    )
}

impl crate::split_catalog::StructureTarget for PageCloneContext<'_> {
    fn new_object_id(&mut self) -> ObjectId {
        self.target.new_object_id()
    }

    fn set_object(&mut self, id: ObjectId, object: Object) {
        self.target.set_object(id, object);
    }

    fn set_owner_struct_parents(&mut self, id: ObjectId, key: Option<i64>) {
        if let Some(obj) = self.target.objects.get_mut(&id) {
            let dict = match obj {
                Object::Dictionary(d) => d,
                Object::Stream(s) => &mut s.dict,
                _ => return,
            };
            match key {
                Some(k) => dict.set("StructParents", k),
                None => {
                    dict.remove(b"StructParents");
                }
            }
        }
    }

    fn set_owner_struct_parent(&mut self, id: ObjectId, key: Option<i64>) {
        if let Some(obj) = self.target.objects.get_mut(&id) {
            let dict = match obj {
                Object::Dictionary(d) => d,
                Object::Stream(s) => &mut s.dict,
                _ => return,
            };
            match key {
                Some(k) => dict.set("StructParent", k),
                None => {
                    dict.remove(b"StructParent");
                }
            }
        }
    }

    fn clone_metadata(&mut self, source_index: usize, object: Object) -> Result<Object> {
        self.clone_object_references(source_index, object)
    }
}

/// For insertion, a source after the first that defines no page labels
/// joins the label range its pages land in. For a merge, all
/// contributing sources' remapped outlines are concatenated in source order.
fn page_subset<S: ByteSource>(
    raw_sources: &[SourcePdf<S>],
    sources: &[&Document],
    source_page_lists: &[&[ObjectId]],
    page_sequence: &[PageCloneSource],
    edit: PageStructureEdit,
) -> Result<PageSubset> {
    if page_sequence.is_empty() {
        return Err("A page subset must contain at least one page".into());
    }

    let mut target = Document::with_version(
        sources
            .iter()
            .map(|document| document.version.as_str())
            .max()
            .unwrap_or("1.4"),
    );
    let pages_id = target.new_object_id();
    let named_destinations = sources
        .iter()
        .zip(source_page_lists)
        .map(|(&doc, &pages)| NamedDestinations::with_pages(doc, pages.to_vec()))
        .collect();
    let mut clone_context = PageCloneContext {
        sources: sources.to_vec(),
        source_reals: raw_sources
            .iter()
            .map(|source| Some(source.reals()))
            .collect(),
        inherited_pages: (0..sources.len()).map(|_| None).collect(),
        geometry_caches: (0..sources.len())
            .map(|_| crate::page_geometry::PageGeometryCache::default())
            .collect(),
        target,
        pages_id,
        object_map: HashMap::with_capacity(
            sources
                .iter()
                .map(|doc| doc.objects.len())
                .sum::<usize>()
                .min(65_536),
        ),
        retained_pages: sources
            .iter()
            .zip(source_page_lists)
            .map(|(_, pages)| HashMap::with_capacity(pages.len()))
            .collect(),
        named_destinations,
        completed_pages: HashSet::with_capacity(page_sequence.len()),
        pending_objects: Vec::with_capacity(256),
    };
    for source in page_sequence {
        let out_id = *clone_context
            .object_map
            .entry((source.document_index, source.page_id))
            .or_insert_with(|| clone_context.target.new_object_id());
        clone_context.retained_pages[source.document_index].insert(source.page_id, out_id);
    }
    let page_ids = page_sequence
        .iter()
        .map(|source| clone_context.clone_page(*source))
        .collect::<Result<Vec<_>>>()?;

    let kids = page_ids
        .iter()
        .copied()
        .map(Object::Reference)
        .collect::<Vec<_>>();
    clone_context.target.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => page_ids.len() as u32,
        }
        .into(),
    );
    let mut decode_stream =
        |source_index: usize, stream_id: ObjectId, max_bytes: usize| -> Result<Vec<u8>> {
            let source = &raw_sources[source_index];
            let stream = source.document.get_object(stream_id)?.as_stream()?;
            let cow = source.with_bytes(stream_id, stream, max_bytes)?;
            Ok(crate::load_policy::decompressed_stream_with_limit(
                &cow, max_bytes,
            )?)
        };
    let mut catalog = dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    };
    let extract_options = match edit {
        PageStructureEdit::Extract { options, .. } => options,
        _ => ExtractOptions::default(),
    };
    preserve_single_source_document_metadata(&mut clone_context, 0, &mut catalog, extract_options)?;

    // Build contributing sources in deterministic source order.
    let mut contributing_indices = Vec::new();
    let mut damaged_attachments = Vec::new();
    let mut disabled_actions = Vec::new();
    for source_index in 0..sources.len() {
        if page_sequence
            .iter()
            .any(|page| page.document_index == source_index)
        {
            contributing_indices.push(source_index);
        }
    }

    let mut insertion = None;
    let marked_pages = match edit {
        PageStructureEdit::Insert { after_page } => source_page_lists[0][..after_page as usize]
            .iter()
            .copied()
            .collect(),
        #[cfg(not(target_family = "wasm"))]
        PageStructureEdit::DeleteAndPruneBookmarks(pages) => pages
            .iter()
            .map(|&page| source_page_lists[0][page as usize - 1])
            .collect::<HashSet<_>>(),
        _ => HashSet::new(),
    };
    let mut outline_trees = Vec::new();
    for &source_index in &contributing_indices {
        let source_doc = clone_context.sources[source_index];
        let Ok(outlines_obj) = source_doc.catalog()?.get(b"Outlines").cloned() else {
            continue;
        };
        let expand_names = source_index > 0;
        let tree = {
            let named = &clone_context.named_destinations[source_index];
            let retained = &clone_context.retained_pages[source_index];
            let mut remap_dest = |dest: &Object| -> Result<Option<Object>> {
                Ok(named.remap_local_subset(dest, &|id| retained.get(&id).copied(), expand_names))
            };
            let marked = |node: &Dictionary| {
                if source_index == 0 && marked_pages.is_empty() {
                    return false;
                }
                // Only a definite local destination identifies a page in this input.
                let destination = match (node.get(b"Dest").ok(), node.get(b"A").ok()) {
                    (Some(dest), None) => Some(dest),
                    (None, Some(_)) => action_dictionary(source_doc, node, b"A")
                        .filter(|a| {
                            a.get_deref(b"S", source_doc).and_then(Object::as_name).ok()
                                == Some(b"GoTo")
                        })
                        .and_then(|a| a.get(b"D").ok()),
                    _ => None,
                };
                let selected = |id| {
                    let included = if source_index == 0 {
                        marked_pages.contains(&id)
                    } else {
                        retained.contains_key(&id)
                    };
                    included.then_some(id)
                };
                destination
                    .is_some_and(|dest| named.remap_local_subset(dest, &selected, false).is_some())
            };
            let mut tree = collect_remapped_outline(
                source_doc,
                &outlines_obj,
                &mut remap_dest,
                |id| retained.get(&id).map(|_| id),
                |node| {
                    #[cfg(not(target_family = "wasm"))]
                    {
                        matches!(edit, PageStructureEdit::DeleteAndPruneBookmarks(_))
                            && marked(node)
                    }
                    #[cfg(target_family = "wasm")]
                    {
                        let _ = node;
                        false
                    }
                },
            )?;
            if let (PageStructureEdit::Insert { .. }, Some(tree)) = (edit, &mut tree) {
                // Parents precede children. Keep a heading if any descendant has a target.
                let mut keep = vec![false; tree.nodes.len()];
                for (i, node) in tree.nodes.iter().enumerate().rev() {
                    keep[i] = node.children.iter().any(|&child| keep[child])
                        || marked(source_doc.get_dictionary(node.id.unwrap())?);
                }
                if source_index > 0 {
                    // Discard unused payloads before copying references or scoping actions.
                    let mut index = vec![0; keep.len()];
                    for (i, node) in std::mem::take(&mut tree.nodes).into_iter().enumerate() {
                        if keep[i] {
                            index[i] = tree.nodes.len();
                            tree.nodes.push(node);
                        }
                    }
                    let remap = |i: &mut usize| {
                        let kept = keep[*i];
                        *i = index[*i];
                        kept
                    };
                    tree.root_children.retain_mut(remap);
                    for node in &mut tree.nodes {
                        node.children.retain_mut(remap);
                    }
                } else {
                    let cut =
                        |ids: &[usize]| ids.iter().rposition(|&i| keep[i]).map_or(0, |i| i + 1);
                    let mut siblings = &tree.root_children;
                    insertion = Some((None, cut(siblings)));
                    while let Some(&parent) = siblings.iter().rev().find(|&&i| keep[i]) {
                        siblings = &tree.nodes[parent].children;
                        let at = cut(siblings);
                        if at < siblings.len() {
                            insertion = Some((Some(parent), at));
                        }
                    }
                }
            }
            tree
        };
        if let Some(mut tree) = tree {
            for dict in
                std::iter::once(&mut tree.root).chain(tree.nodes.iter_mut().map(|n| &mut n.entry))
            {
                for (key, value) in dict.iter_mut() {
                    *value = match key.as_slice() {
                        b"Dest" | b"SE" => continue,
                        b"A" => clone_context.clone_action_payload(source_index, value.clone())?,
                        _ => clone_context.clone_object_references(source_index, value.clone())?,
                    };
                }
            }
            outline_trees.push((source_index, tree));
        }
    }
    let mut omitted = HashSet::new();
    if sources.len() == 1 {
        let source = sources[0];
        let mut annotations = crate::split_output::SplitAnnotationMap::new();
        for page in page_sequence {
            let output_page = clone_context.object_map[&(0, page.page_id)];
            for entry in crate::split_navigation::source_annotation_entries(source, page.page_id)? {
                if let Some(id) = source.dereference(&entry)?.0 {
                    let copy = *clone_context
                        .object_map
                        .get(&(0, id))
                        .ok_or("Retained annotation was not cloned")?;
                    // A widget pages share is one copy, so one membership.
                    annotations
                        .entry(id)
                        .or_insert_with(|| vec![(output_page, copy)]);
                }
            }
        }
        let identities = &clone_context.object_map;
        let mut fields = crate::split_catalog::split_forms::FieldWalk::default();
        let form = crate::split_catalog::split_forms::split_form_with_copy(
            source,
            &mut clone_context.target,
            &annotations,
            &mut fields,
            &mut |object| {
                map_page_object_references(object, None, &mut |id| {
                    let id = source.dereference(&Object::Reference(id))?.0.unwrap_or(id);
                    if let Some(copy) = identities.get(&(0, id)) {
                        return Ok(Object::Reference(*copy));
                    }
                    // Removed page/tree references were nulled by the worklist cloner.
                    if source
                        .get_dictionary(id)
                        .ok()
                        .and_then(|dict| {
                            dict.get(b"Type")
                                .ok()
                                .and_then(|value| value.as_name().ok())
                        })
                        .is_some_and(|kind| matches!(kind, b"Page" | b"Pages"))
                    {
                        return Ok(Object::Null);
                    }
                    Err("Form property was not cloned".into())
                })
            },
        )?;
        if let Some(form) = form {
            catalog.set("AcroForm", form);
            if page_sequence.len() < source_page_lists[0].len() {
                let original = fields.original_answers(source)?;
                omitted = fields.omitted_answers(&mut clone_context.target, original, |id| {
                    identities.get(&(0, id)).copied()
                })?;
                if !omitted.is_empty() {
                    disabled_actions = form_actions::scope_actions(
                        &mut clone_context,
                        &mut catalog,
                        &mut outline_trees,
                        &HashMap::new(),
                        Vec::new(),
                        Some(&omitted),
                    )?;
                }
            }
        } else {
            catalog.remove(b"AcroForm");
        }
    } else {
        disabled_actions = add_imported_fields(
            &mut clone_context,
            &mut catalog,
            page_sequence,
            &mut outline_trees,
            &mut decode_stream,
        )?;
        damaged_attachments = attachments::merge_attachments(
            &mut clone_context,
            &contributing_indices,
            &mut catalog,
        )?;
    }

    if matches!(
        edit,
        PageStructureEdit::Merge | PageStructureEdit::Insert { .. }
    ) {
        detach_document_forms(
            &mut clone_context,
            &mut catalog,
            &contributing_indices,
            &mut disabled_actions,
        )?;
    }

    // Merge optional-content properties across contributing sources before final prune.
    let mut oc_sources = Vec::with_capacity(contributing_indices.len());
    for &source_index in &contributing_indices {
        let catalog_id = sources[source_index].trailer.get(b"Root")?.as_reference()?;
        oc_sources.push(crate::catalog::OptionalContentSource {
            index: source_index,
            document: sources[source_index],
            catalog_id,
        });
    }
    if let Some(oc_properties) = crate::catalog::merge_optional_content(
        &oc_sources,
        crate::catalog::OptionalContentMode::Preserve,
        |source_index, object_id| clone_context.clone_indirect_object(source_index, object_id),
    )? {
        catalog.set("OCProperties", Object::Dictionary(oc_properties));
    }

    // Build output StructTreeRoot / ParentTree / MarkInfo from contributing sources.
    let mut retained_objects_by_source: Vec<HashMap<ObjectId, ObjectId>> =
        (0..sources.len()).map(|_| HashMap::new()).collect();
    for (&(idx, src_id), &target_id) in &clone_context.object_map {
        retained_objects_by_source[idx].insert(src_id, target_id);
    }
    let mut structure_sources = Vec::with_capacity(contributing_indices.len());
    for &source_index in &contributing_indices {
        let retained_pages = clone_context.retained_pages[source_index].clone();
        let retained_objects = std::mem::take(&mut retained_objects_by_source[source_index]);
        structure_sources.push(crate::split_catalog::StructureSource {
            source_index,
            document: sources[source_index],
            all_source_pages: source_page_lists[source_index],
            retained_pages,
            retained_objects,
        });
    }
    let rebuilt_structure = crate::split_catalog::rebuild_structure_tree(
        &structure_sources,
        &mut clone_context,
        &mut decode_stream,
    )?;
    if let Some(id) = crate::outline::write_remapped(
        &mut clone_context.target,
        outline_trees,
        &rebuilt_structure.elements,
        false,
        insertion,
    )? {
        catalog.set("Outlines", id);
    }
    if let Some(root_id) = rebuilt_structure.struct_tree_root {
        catalog.set("StructTreeRoot", root_id);
        if let Some(mark_info) = rebuilt_structure.mark_info {
            catalog.set("MarkInfo", mark_info);
        }
    }

    let catalog_id = clone_context.target.add_object(catalog);
    clone_context.target.trailer.set("Root", catalog_id);
    if sources.len() > 1 {
        // A /Parent chain alone does not prove the field lists this widget in /Kids.
        let pdf = &clone_context.target;
        let attached: HashSet<_> = form_nodes(pdf, |_, _| true).into_iter().collect();
        for &input in &contributing_indices {
            if form_nodes(sources[input], |_, _| true)
                .into_iter()
                .filter_map(|id| clone_context.object_map.get(&(input, id)))
                .any(|id| !attached.contains(id) && is_widget(pdf, &Object::Reference(*id)))
            {
                disabled_actions.push(DisabledAction {
                    input,
                    action: FormAction::Field,
                });
            }
        }
    }
    set_subset_page_labels(
        &mut clone_context.target,
        sources,
        source_page_lists,
        page_sequence,
        matches!(edit, PageStructureEdit::Insert { .. }),
    )?;
    let mut origins = clone_context
        .object_map
        .iter()
        .map(|(source, target)| (*target, *source))
        .collect::<HashMap<_, _>>();
    let mut removed = HashSet::new();
    for &source_index in &contributing_indices {
        let retained = &clone_context.retained_pages[source_index];
        let removed_pages = source_page_lists[source_index]
            .iter()
            .copied()
            .filter(|page| !retained.contains_key(page));
        removed.extend(
            objects_reached_by_pages(sources[source_index], removed_pages)
                .into_iter()
                .filter_map(|id| clone_context.object_map.get(&(source_index, id))),
        );
    }
    prune_removed_page_resources(
        &mut clone_context.target,
        &page_ids,
        &removed,
        |id, stream| {
            let Some(&(source_index, source_id)) = origins.get(&id) else {
                return Some(stream.clone());
            };
            raw_sources[source_index]
                .with_bytes(source_id, stream, MAX_DECOMPRESSED_PDF_STREAM_BYTES)
                .ok()
                .map(std::borrow::Cow::into_owned)
        },
    );
    clone_context.target.prune_objects();
    verify_omitted_answers(&clone_context.target, &omitted)?;
    if extract_options != ExtractOptions::default() {
        // Removing the catalog edge is insufficient when a retained page,
        // annotation or another catalog entry owns the same stream. Check
        // source identities after pruning and before writing any output.
        let source = sources[0];
        let catalog = source.catalog()?;
        let mut pending = Vec::new();
        if !extract_options.include_metadata {
            for value in [catalog.get(b"Metadata"), source.trailer.get(b"Info")]
                .into_iter()
                .flatten()
            {
                collect_object_references(value, &mut pending);
            }
        }
        if !extract_options.include_attachments {
            for value in [catalog.get(b"AF"), catalog.get(b"Collection")]
                .into_iter()
                .flatten()
            {
                collect_object_references(value, &mut pending);
            }
            if let Ok(names) = catalog.get(b"Names") {
                let names = source.resolved(names)?;
                if !names.is_null() {
                    if let Ok(files) = names.as_dict()?.get(b"EmbeddedFiles") {
                        collect_object_references(files, &mut pending);
                    }
                }
            }
        }
        let mut seen = HashSet::new();
        while let Some(id) = pending.pop() {
            if !seen.insert(id) {
                continue;
            }
            if clone_context
                .object_map
                .get(&(0, id))
                .is_some_and(|copy| clone_context.target.objects.contains_key(copy))
            {
                return Err(
                    "Cannot omit shared PDF data: a retained page or document item still uses it"
                        .into(),
                );
            }
            let object = source
                .objects
                .get(&id)
                .ok_or("Cannot verify omitted PDF data")?;
            // For streams this visits only the dictionary, including /Params.
            collect_object_references(object, &mut pending);
        }
    }
    // The catalog keeps the main source's entries, and their spellings.
    if let Ok(root) = sources[0]
        .trailer
        .get(b"Root")
        .and_then(Object::as_reference)
    {
        origins.insert(catalog_id, (0, root));
    }
    Ok(PageSubset {
        page_count: page_ids.len() as u32,
        origins,
        inherited_pages: clone_context.inherited_pages,
        document: clone_context.target,
        damaged_attachments,
        disabled_actions,
    })
}

pub(crate) fn preserve_single_source_document_metadata(
    clone_context: &mut PageCloneContext,
    source_index: usize,
    catalog: &mut Dictionary,
    options: ExtractOptions,
) -> Result<()> {
    let source_document = clone_context.source(source_index)?;
    let source_catalog = source_document.catalog()?.clone();
    for (key, value) in source_catalog.iter() {
        // For several documents merge_attachments owns the combined associations.
        if key.as_slice() == b"AF" && clone_context.sources.len() > 1 {
            continue;
        }
        if matches!(
            key.as_slice(),
            b"Type"
                | b"Pages"
                | b"PageLabels"
                | b"StructTreeRoot"
                | b"MarkInfo"
                | b"OCProperties"
                | b"Outlines"
                | b"OpenAction"
                | b"Dests"
                | b"Names"
        ) {
            continue;
        }
        if !options.include_metadata && key.as_slice() == b"Metadata" {
            continue;
        }
        if !options.include_attachments && matches!(key.as_slice(), b"AF" | b"Collection") {
            continue;
        }
        catalog.set(
            key.clone(),
            clone_context.clone_object_references(source_index, value.clone())?,
        );
    }

    // Pre-map legacy /Dests dictionary so excluded page targets are dropped
    // instead of turning into [null /Mode ...].
    if let Some(dests) = source_catalog
        .get(b"Dests")
        .ok()
        .and_then(|value| deref_local(clone_context.sources[source_index], value))
        .and_then(|value| value.as_dict().ok())
    {
        let named = &clone_context.named_destinations[source_index];
        let retained = &clone_context.retained_pages[source_index];
        let mut mapped = Dictionary::new();
        for (key, destination) in dests.iter() {
            if let Some(remapped) =
                named.remap_local_subset(destination, &|id| retained.get(&id).copied(), true)
            {
                mapped.set(key.clone(), remapped);
            }
        }
        if !mapped.is_empty() {
            catalog.set("Dests", mapped);
        }
    }

    // Pre-map /Names /Dests while preserving all unrelated name trees
    // (JavaScript, EmbeddedFiles, AP, etc.).
    if let Some(source_names) = source_catalog
        .get(b"Names")
        .ok()
        .and_then(|value| deref_local(clone_context.sources[source_index], value))
        .and_then(|value| value.as_dict().ok())
        .cloned()
    {
        let mut mapped_names = Dictionary::new();
        for (key, value) in source_names.iter() {
            if key.as_slice() == b"Dests" {
                let source_doc = clone_context.sources[source_index];
                let named = &clone_context.named_destinations[source_index];
                let retained = &clone_context.retained_pages[source_index];
                let pairs = collect_remapped_name_tree_dests(source_doc, value, &mut |dest| {
                    Ok(named.remap_local_subset(dest, &|id| retained.get(&id).copied(), true))
                })?;
                if !pairs.is_empty() {
                    mapped_names.set("Dests", dictionary! { "Names" => pairs });
                }
            } else if !options.include_attachments && key.as_slice() == b"EmbeddedFiles" {
                continue;
            } else {
                mapped_names.set(
                    key.clone(),
                    clone_context.clone_object_references(source_index, value.clone())?,
                );
            }
        }
        if !mapped_names.is_empty() {
            catalog.set("Names", mapped_names);
        }
    }

    // Pre-map /OpenAction through the shared action/destination policy.
    // A GoTo targeting an excluded page removes /OpenAction completely
    // (never leaving [null ...] and never promoting a dormant /Next).
    if let Ok(open_action) = source_catalog.get(b"OpenAction") {
        let direct_retained_page = open_action
            .as_reference()
            .ok()
            .and_then(|id| clone_context.retained_pages[source_index].get(&id).copied());
        if let Some(out_page_id) = direct_retained_page {
            catalog.set("OpenAction", Object::Reference(out_page_id));
        } else {
            let remapped = {
                let source_doc = clone_context.sources[source_index];
                let named = &clone_context.named_destinations[source_index];
                let retained = &clone_context.retained_pages[source_index];
                remap_open_action(
                    source_doc,
                    open_action,
                    &mut |dest| {
                        Ok(named.remap_local_subset(dest, &|id| retained.get(&id).copied(), false))
                    },
                    &mut |value| Ok(value.clone()),
                )?
            };
            if let Some(remapped) = remapped {
                let final_action = if matches!(remapped, Object::Dictionary(_)) {
                    clone_context.clone_action_payload(source_index, remapped)?
                } else {
                    remapped
                };
                catalog.set("OpenAction", final_action);
            }
        }
    }

    if options.include_metadata {
        let source_info = clone_context
            .source(source_index)?
            .trailer
            .get(b"Info")
            .ok()
            .cloned();
        match source_info {
            Some(Object::Reference(info_id)) => {
                let new_info_id = clone_context.clone_indirect_object(source_index, info_id)?;
                clone_context.target.trailer.set("Info", new_info_id);
            }
            Some(info) => {
                let info = clone_context.clone_object_references(source_index, info)?;
                clone_context.target.trailer.set("Info", info);
            }
            None => {}
        }
    }

    Ok(())
}

/// A signature covers the exact original bytes. An XFA template describes one
/// document. Keep the ordinary AcroForm fallback, never the old attestations.
#[derive(Default)]
pub(crate) struct FormDetachment {
    pub(crate) xfa: bool,
    pub(crate) signed: bool,
}

pub(crate) fn form_detachment(
    source: &Document,
    retained: impl IntoIterator<Item = ObjectId>,
    input: usize,
) -> Result<FormDetachment> {
    use crate::conformance::{catalog_xfa_form, document_is_signed};
    let xfa = if let Some(kind) = catalog_xfa_form(source) {
        let mut fallback = false;
        if kind == "hybrid" {
            for id in retained {
                let entries = crate::split_navigation::source_annotation_entries(source, id)?;
                if entries.iter().any(|item| is_widget(source, item)) {
                    fallback = true;
                    break;
                }
            }
        }
        if !fallback {
            return Err(format!(
                "PDF input {} requires XFA rendering and has no reliable AcroForm fallback",
                input + 1
            )
            .into());
        }
        true
    } else {
        false
    };
    Ok(FormDetachment {
        xfa,
        signed: document_is_signed(source),
    })
}

pub(crate) fn detach_form_catalog(
    target: &Document,
    catalog: &mut Dictionary,
    detach: &FormDetachment,
) {
    if detach.xfa {
        catalog.remove(b"NeedsRendering");
        if let Some(mut form) = action_dictionary(target, catalog, b"AcroForm").cloned() {
            form.remove(b"XFA");
            catalog.set("AcroForm", form);
        }
    }
    if detach.signed {
        catalog.remove(b"Perms");
    }
}

pub(crate) fn has_signature_value(source: &Document, field: &Dictionary) -> bool {
    action_dictionary(source, field, b"V")
        .is_some_and(|value| crate::conformance::dictionary_is_signature(source, value))
}

fn detach_document_forms(
    context: &mut PageCloneContext,
    catalog: &mut Dictionary,
    inputs: &[usize],
    disabled: &mut Vec<DisabledAction>,
) -> Result<()> {
    let mut signed = HashSet::new();
    for &input in inputs {
        let source = context.sources[input];
        let detach = form_detachment(source, context.retained_pages[input].keys().copied(), input)?;
        if detach.xfa {
            disabled.push(DisabledAction {
                input,
                action: FormAction::Xfa,
            });
        }
        if detach.signed {
            signed.insert(input);
            disabled.push(DisabledAction {
                input,
                action: FormAction::Signature,
            });
        }
        if input == 0 {
            detach_form_catalog(&context.target, catalog, &detach);
        }
    }
    if !signed.is_empty() {
        for (&(input, original), &copy) in &context.object_map {
            if !signed.contains(&input) {
                continue;
            }
            let source = context.sources[input];
            if source
                .get_dictionary(original)
                .ok()
                .is_some_and(|field| has_signature_value(source, field))
            {
                context.target.get_dictionary_mut(copy)?.remove(b"V");
            }
        }
    }
    disabled.sort_unstable();
    disabled.dedup();
    Ok(())
}

/// The names one category of form resources has taken, and the next suffix to try for each.
struct ResourceNames {
    reserved: HashSet<Vec<u8>>,
    next_suffix: HashMap<Vec<u8>, u32>,
}

fn is_widget(pdf: &Document, item: &Object) -> bool {
    deref_local(pdf, item)
        .and_then(|obj| obj.as_dict().ok())
        .and_then(|field| field.get_deref(b"Subtype", pdf).ok()?.as_name().ok())
        == Some(b"Widget")
}

/// Adds data fields and fields of widgets on imported pages to the output's
/// form; an input's own document scripts stay behind, while imported
/// `/DR` resources (with colliding font names deterministically renamed and
/// rewritten in affected `/DA` strings), inherited `/DA`, and conditional
/// `/NeedAppearances` are merged cleanly. A field whose top-level name the form
/// already holds is renamed `name+N`, as qpdf renames it. The calculation order
/// of each input follows that of the inputs before it. A widget without a field
/// type, or with a /Parent loop, keeps its appearance but joins no field.
fn add_imported_fields(
    clone_context: &mut PageCloneContext,
    catalog: &mut Dictionary,
    page_sequence: &[PageCloneSource],
    outlines: &mut [(usize, crate::internal_destinations::RemappedOutlineTree)],
    decode_stream: &mut impl FnMut(usize, ObjectId, usize) -> Result<Vec<u8>>,
) -> Result<Vec<DisabledAction>> {
    let mut roots: Vec<(usize, ObjectId)> = Vec::new();
    let mut seen_roots: HashSet<ObjectId> = HashSet::new();
    let mut seen_root_nodes: HashSet<(ObjectId, ObjectId)> = HashSet::new();
    let mut retained_widgets: HashSet<ObjectId> = HashSet::new();
    let mut imported_fields: BTreeMap<usize, Vec<(ObjectId, ObjectId)>> = BTreeMap::new();

    let mut visited_forms = HashSet::new();
    for page in page_sequence.iter().filter(|page| page.document_index > 0) {
        let source_index = page.document_index;
        let source = clone_context.sources[source_index];
        let widgets = crate::split_navigation::source_annotation_entries(source, page.page_id)?;
        let widgets = widgets
            .iter()
            .filter(|item| is_widget(source, item))
            .filter_map(|item| Some((deref_local_with_id(source, item)?.0?, true)));
        let data = if visited_forms.insert(source_index) {
            // Terminal data fields have no annotation in a page's /Annots.
            form_nodes(source, |field, leaf| {
                let subtype = field.get_deref(b"Subtype", source);
                leaf && matches!(subtype, Err(_) | Ok(Object::Null))
                    && matches!(field.get_deref(b"T", source), Ok(Object::String(..)))
            })
        } else {
            Vec::new()
        };
        for (id, widget) in widgets.chain(data.into_iter().map(|id| (id, false))) {
            let Some((src_root_id, chain)) = field_root_chain(source, id) else {
                continue;
            };
            // Data fields have no annotation to bring them over with a page.
            let cloned_root_id = clone_context.clone_indirect_object(source_index, src_root_id)?;
            let fields = imported_fields.entry(source_index).or_default();
            if seen_roots.insert(cloned_root_id) {
                roots.push((source_index, cloned_root_id));
            }
            if widget {
                retained_widgets.extend(clone_context.object_map.get(&(source_index, id)).copied());
            }
            for src_node_id in chain {
                if let Some(&cloned_node_id) =
                    clone_context.object_map.get(&(source_index, src_node_id))
                {
                    if seen_root_nodes.insert((cloned_root_id, cloned_node_id)) {
                        fields.push((src_node_id, cloned_node_id));
                    }
                }
            }
        }
    }

    let resolved = |document: &Document, object: Option<&Object>| {
        object
            .and_then(|object| deref_local(document, object))
            .cloned()
    };
    let mut form = resolved(&clone_context.target, catalog.get(b"AcroForm").ok())
        .and_then(|form| form.as_dict().ok().cloned())
        .unwrap_or_default();
    let mut fields = resolved(&clone_context.target, form.get(b"Fields").ok())
        .and_then(|fields| fields.as_array().ok().cloned())
        .unwrap_or_default();
    let carried = fields.len();
    fields.retain(|field| {
        crate::split_catalog::split_forms::is_form_field(&clone_context.target, field)
    });
    let field_name = |document: &Document, id: ObjectId| {
        let name = document.get_dictionary(id).ok()?.get(b"T").ok()?;
        lopdf::decode_text_string(deref_local(document, name)?).ok()
    };
    let mut names = fields
        .iter()
        .filter_map(|field| field_name(&clone_context.target, field.as_reference().ok()?))
        .collect::<HashSet<_>>();
    let mut renames_by_source: HashMap<usize, HashMap<String, String>> = HashMap::new();
    renames_by_source.insert(
        0,
        names
            .iter()
            .map(|name| (name.clone(), name.clone()))
            .collect(),
    );
    let mut disabled = Vec::new();
    // A document initializer runs against the entire new catalog. Leaving
    // the first one active would let it iterate over later inputs' fields.
    for (input, &source) in clone_context.sources.iter().enumerate() {
        if input == 0 && roots.is_empty() {
            continue;
        }
        let original = source.catalog()?;
        let named = action_dictionary(source, original, b"Names")
            .is_some_and(|names| names.has(b"JavaScript"));
        let dropped_event = input != 0 && has_document_scripts(source, original);
        if named || dropped_event {
            disabled.push(DisabledAction {
                input,
                action: FormAction::Script,
            });
        }
        if input == 0 && named {
            if let Some(mut names) =
                action_dictionary(&clone_context.target, catalog, b"Names").cloned()
            {
                names.remove(b"JavaScript");
                catalog.set("Names", names);
            }
        }
    }
    if roots.is_empty() && fields.len() == carried {
        return form_actions::scope_actions(
            clone_context,
            catalog,
            outlines,
            &renames_by_source,
            disabled,
            None,
        );
    }

    // Merge imported AcroForm/DR once per contributing source, preserving primary
    // resource names, reusing identical mapped values, and deterministically
    // renaming collisions (recording Font renames for /DA rewriting).
    let mut merged_dr = resolved(&clone_context.target, form.get(b"DR").ok())
        .and_then(|dr| dr.as_dict().ok().cloned())
        .unwrap_or_default();
    let mut resource_names: HashMap<Vec<u8>, ResourceNames> = HashMap::new();
    let mut font_renames_by_source: HashMap<usize, HashMap<Vec<u8>, Vec<u8>>> = HashMap::new();
    let mut imported_doc_da_by_source: HashMap<usize, Object> = HashMap::new();

    for &source_index in imported_fields.keys() {
        let src_form = {
            let source = clone_context.source(source_index)?;
            resolved(source, source.catalog()?.get(b"AcroForm").ok())
                .and_then(|obj| obj.as_dict().ok().cloned())
        };
        let Some(src_form) = src_form else {
            continue;
        };
        let mut font_renames: HashMap<Vec<u8>, Vec<u8>> = HashMap::new();
        let src_dr = {
            let source = clone_context.source(source_index)?;
            resolved(source, src_form.get(b"DR").ok()).and_then(|obj| obj.as_dict().ok().cloned())
        };
        if let Some(src_dr) = src_dr {
            for (category_key, src_cat_obj) in src_dr.iter() {
                let resolved_src_cat = {
                    let source = clone_context.source(source_index)?;
                    deref_local(source, src_cat_obj).cloned()
                };
                match resolved_src_cat {
                    Some(Object::Array(src_items)) if category_key.as_slice() == b"ProcSet" => {
                        let mut target_items =
                            resolved(&clone_context.target, merged_dr.get(b"ProcSet").ok())
                                .and_then(|obj| obj.as_array().ok().cloned())
                                .unwrap_or_default();
                        for item in src_items {
                            let cloned =
                                clone_context.clone_object_references(source_index, item)?;
                            if !target_items.contains(&cloned) {
                                target_items.push(cloned);
                            }
                        }
                        merged_dr.set("ProcSet", Object::Array(target_items));
                    }
                    Some(Object::Dictionary(src_cat_dict)) => {
                        let mut target_cat_dict = match merged_dr.get_mut(category_key) {
                            Ok(Object::Dictionary(merged)) => std::mem::take(merged),
                            _ => resolved(&clone_context.target, merged_dr.get(category_key).ok())
                                .and_then(|obj| obj.as_dict().ok().cloned())
                                .unwrap_or_default(),
                        };
                        // Every name of a source gets into the target, so names are only added
                        // and every suffix below the next one stays taken.
                        let ResourceNames {
                            reserved,
                            next_suffix,
                        } = resource_names
                            .entry(category_key.clone())
                            .or_insert_with(|| ResourceNames {
                                reserved: target_cat_dict.iter().map(|(k, _)| k.clone()).collect(),
                                next_suffix: HashMap::new(),
                            });
                        reserved.extend(src_cat_dict.iter().map(|(k, _)| k.clone()));
                        for (res_name, src_res_val) in src_cat_dict.iter() {
                            let cloned_val = clone_context
                                .clone_object_references(source_index, src_res_val.clone())?;
                            match target_cat_dict.get(res_name) {
                                Err(_) => {
                                    target_cat_dict.set(res_name.clone(), cloned_val);
                                }
                                Ok(existing) if *existing == cloned_val => {
                                    // Identical mapped resource: reuse the primary name.
                                }
                                Ok(_) => {
                                    let suffix: &mut u32 =
                                        next_suffix.entry(res_name.clone()).or_insert(1);
                                    let candidate = loop {
                                        let mut name = res_name.clone();
                                        name.push(b'_');
                                        name.extend_from_slice(suffix.to_string().as_bytes());
                                        *suffix = suffix.saturating_add(1);
                                        if reserved.insert(name.clone()) {
                                            break name;
                                        }
                                    };
                                    target_cat_dict.set(candidate.clone(), cloned_val);
                                    if category_key.as_slice() == b"Font" {
                                        font_renames.insert(res_name.clone(), candidate);
                                    }
                                }
                            }
                        }
                        merged_dr.set(category_key.clone(), Object::Dictionary(target_cat_dict));
                    }
                    _ => {}
                }
            }
        }

        font_renames_by_source.insert(source_index, font_renames);
    }

    // A missing font should still use the reader's fallback. Wait for the final
    // resource names, since a later input can also capture a primary field's /DA.
    let fonts: HashSet<_> = action_dictionary(&clone_context.target, &merged_dr, b"Font")
        .into_iter()
        .flat_map(|fonts| fonts.iter().map(|(key, _)| key.clone()))
        .collect();
    let fallback = (0..)
        .map(|n| format!("MissingFont_{n}").into_bytes())
        .find(|key| !fonts.contains(key))
        .unwrap();
    for input in std::iter::once(0).chain(imported_fields.keys().copied()) {
        let source = clone_context.sources[input];
        let Some(original) = action_dictionary(source, source.catalog()?, b"AcroForm") else {
            continue;
        };
        let original_fonts = action_dictionary(source, original, b"DR")
            .and_then(|dr| action_dictionary(source, dr, b"Font"));
        let renames = font_renames_by_source.get(&input);
        let rename = |name: &[u8]| {
            if let Some(key) = renames.and_then(|map| map.get(name)) {
                return Some(key.as_slice());
            }
            (fonts.contains(name) && !original_fonts.is_some_and(|dict| dict.has(name)))
                .then_some(fallback.as_slice())
        };
        if let Some(da @ Object::String(..)) = original
            .get(b"DA")
            .ok()
            .and_then(|da| deref_local(source, da))
        {
            let rewritten = rewrite_da_if_changed(da, rename);
            if input == 0 {
                if let Some(da) = rewritten {
                    form.set("DA", da);
                }
            } else {
                let da = rewritten.unwrap_or_else(|| da.clone());
                if !matches!(
                    form.get(b"DA")
                        .ok()
                        .and_then(|da| deref_local(&clone_context.target, da)),
                    Some(Object::String(..))
                ) {
                    form.set("DA", da.clone());
                }
                imported_doc_da_by_source.insert(input, da);
            }
        }
        if fonts.len() == original_fonts.map_or(0, Dictionary::len)
            && renames.is_none_or(HashMap::is_empty)
        {
            continue;
        }
        let primary;
        let nodes = if let Some(fields) = imported_fields.get(&input) {
            fields
        } else {
            primary = form_nodes(source, |field, _| field.has(b"DA"))
                .into_iter()
                .filter_map(|id| Some((id, *clone_context.object_map.get(&(input, id))?)))
                .collect();
            &primary
        };
        for &(id, copy) in nodes {
            let da = source
                .get_dictionary(id)
                .ok()
                .and_then(|field| deref_local(source, field.get(b"DA").ok()?));
            if let Some(da) = da.and_then(|da| rewrite_da_if_changed(da, rename)) {
                clone_context.target.get_dictionary_mut(copy)?.set("DA", da);
            }
        }
    }
    if !merged_dr.is_empty() {
        form.set("DR", Object::Dictionary(merged_dr));
    }

    // Names are only added, so every suffix below this one stays taken.
    let mut next_suffix: HashMap<String, u64> = HashMap::new();

    for (source_index, copy) in roots {
        let name = field_name(&clone_context.target, copy);
        let root_has_da = clone_context
            .target
            .get_dictionary(copy)
            .ok()
            .and_then(|dict| dict.get(b"DA").ok())
            .and_then(|da| deref_local(&clone_context.target, da))
            .is_some_and(|obj| matches!(obj, Object::String(_, _)));
        let field = clone_context.target.get_dictionary_mut(copy)?;
        if !root_has_da {
            if let Some(doc_da) = imported_doc_da_by_source.get(&source_index) {
                field.set("DA", doc_da.clone());
            }
        }
        if let Some(name) = name {
            let mut unique = name.clone();
            if names.contains(&name) {
                let suffix = next_suffix.entry(name.clone()).or_insert(1);
                while names.contains(&unique) {
                    unique = format!("{name}+{suffix}");
                    *suffix += 1;
                }
                field.set("T", lopdf::text_string(&unique));
            }
            renames_by_source
                .entry(source_index)
                .or_default()
                .entry(name)
                .or_insert_with(|| unique.clone());
            names.insert(unique);
        }
        fields.push(Object::Reference(copy));
    }

    // Readers draw the values of the form again when an imported form asks for
    // it, as its stored appearances can be older than its values, or when an
    // imported widget stores none.
    let asks = |input: &usize| {
        let source = clone_context.sources[*input];
        let form = action_dictionary(source, source.catalog().ok()?, b"AcroForm")?;
        form.get_deref(b"NeedAppearances", source)
            .ok()?
            .as_bool()
            .ok()
    };
    if imported_fields
        .keys()
        .any(|input| asks(input) == Some(true))
        || retained_widgets
            .iter()
            .any(|&widget_id| !widget_has_stored_appearance(&clone_context.target, widget_id))
    {
        form.set("NeedAppearances", Object::Boolean(true));
    }

    // No document has a private script namespace in the result. Apply the
    // same field checks and calculation order projection to the primary.
    if carried != 0 {
        let primary = form_nodes(clone_context.sources[0], |_, _| true)
            .into_iter()
            .filter_map(|id| Some((id, *clone_context.object_map.get(&(0, id))?)))
            .collect();
        imported_fields.insert(0, primary);
    }
    let mut imported_order = Vec::new();
    let shares_fields = imported_fields.len() > 1;
    for (source_index, fields) in imported_fields {
        let source = clone_context.sources[source_index];
        let catalog = source.catalog()?;
        let renames = renames_by_source.entry(source_index).or_default();
        let renamed = renames.iter().any(|(old, new)| old != new);
        let check = shares_fields || renamed || has_document_scripts(source, catalog);
        let mut imported = ImportedForm {
            source,
            input: source_index,
            renames,
            disabled: &mut disabled,
        };
        // A reader can invoke /AA /C even outside /CO. Check each retained field
        // once, then project the original calculation order onto the safe copies.
        let mut retained = HashMap::new();
        for (field, copy) in fields {
            if !check
                || imported.follow_actions(&mut clone_context.target, field, copy, decode_stream)?
            {
                retained.insert(field, copy);
            }
        }
        if let Some(order) = catalog
            .get(b"AcroForm")
            .ok()
            .and_then(|form| deref_local(source, form)?.as_dict().ok())
            .and_then(|form| form.get(b"CO").ok())
            .and_then(|order| deref_local(source, order)?.as_array().ok())
        {
            imported_order.extend(order.iter().filter_map(|entry| {
                let copy = retained.get(&entry.as_reference().ok()?)?;
                Some(Object::Reference(*copy))
            }));
        }
    }
    if imported_order.is_empty() {
        form.remove(b"CO");
    } else {
        form.set("CO", imported_order);
    }

    form.set("Fields", fields);
    catalog.set("AcroForm", form);
    form_actions::scope_actions(
        clone_context,
        catalog,
        outlines,
        &renames_by_source,
        disabled,
        None,
    )
}

/// Imported field scripts may depend on an initializer or a catalog event.
fn has_document_scripts(source: &Document, catalog: &Dictionary) -> bool {
    let dictionary = |key: &[u8]| {
        let value = catalog.get(key).ok()?;
        deref_local(source, value)?.as_dict().ok()
    };
    dictionary(b"Names").is_some_and(|names| names.has(b"JavaScript"))
        || dictionary(b"OpenAction").is_some_and(|action| action.has(b"JS") || action.has(b"Next"))
        || dictionary(b"AA").is_some_and(|actions| {
            actions.iter().any(|(_, value)| {
                deref_local(source, value)
                    .and_then(|v| v.as_dict().ok())
                    .is_some_and(|action| action.has(b"JS") || action.has(b"Next"))
            })
        })
}

/// Rewrite the copy of /AA, leaving other fields sharing the same dictionary
/// untouched. A disabled calculation also leaves the calculation order.
struct ImportedForm<'a> {
    source: &'a Document,
    input: usize,
    renames: &'a HashMap<String, String>,
    disabled: &'a mut Vec<DisabledAction>,
}

impl ImportedForm<'_> {
    fn follow_actions(
        &mut self,
        target: &mut Document,
        field: ObjectId,
        copy: ObjectId,
        decode_stream: &mut impl FnMut(usize, ObjectId, usize) -> Result<Vec<u8>>,
    ) -> Result<bool> {
        let Some(original) = additional_actions(self.source, field) else {
            return Ok(true);
        };
        let mut actions = additional_actions(target, copy)
            .cloned()
            .unwrap_or_default();
        let mut calculate = true;
        for (key, kind) in [
            (b"C", FormAction::Calculation),
            (b"F", FormAction::Formatting),
            (b"V", FormAction::Validation),
            (b"K", FormAction::Keystroke),
        ] {
            let Some(action) = action_dictionary(self.source, original, key) else {
                continue;
            };
            if !action.has(b"JS") && !action.has(b"Next") {
                continue;
            }
            let script = self.follow_script(action, decode_stream);
            if let (Some(script), Some(mut mapped)) =
                (script, action_dictionary(target, &actions, key).cloned())
            {
                mapped.set("JS", lopdf::text_string(&script));
                actions.set(key.to_vec(), mapped);
            } else {
                actions.remove(key);
                self.disabled.push(DisabledAction {
                    input: self.input,
                    action: kind,
                });
                if kind == FormAction::Calculation {
                    calculate = false;
                }
            }
        }
        let field = target.get_dictionary_mut(copy)?;
        if actions.is_empty() {
            field.remove(b"AA");
        } else {
            field.set("AA", actions);
        }
        Ok(calculate)
    }

    fn follow_script(
        &self,
        action: &Dictionary,
        decode_stream: &mut impl FnMut(usize, ObjectId, usize) -> Result<Vec<u8>>,
    ) -> Option<String> {
        if action.has(b"Next") {
            return None;
        }
        let script = match deref_local_with_id(self.source, action.get(b"JS").ok()?)? {
            (_, script @ Object::String(_, _)) => lopdf::decode_text_string(script).ok()?,
            (Some(id), Object::Stream(_)) => {
                let bytes = decode_stream(self.input, id, MAX_CALCULATION_SCRIPT_BYTES).ok()?;
                lopdf::decode_text_string(&Object::String(bytes, lopdf::StringFormat::Literal))
                    .ok()?
            }
            _ => return None,
        };
        calculation::follow_renames(&script, self.renames)
    }
}

fn additional_actions(document: &Document, field: ObjectId) -> Option<&Dictionary> {
    action_dictionary(document, document.get_dictionary(field).ok()?, b"AA")
}

fn action_dictionary<'a>(
    document: &'a Document,
    parent: &'a Dictionary,
    key: &[u8],
) -> Option<&'a Dictionary> {
    deref_local(document, parent.get(key).ok()?)?.as_dict().ok()
}

/// Whether readers can show a retained widget from what it stores.
fn widget_has_stored_appearance(document: &Document, widget_id: ObjectId) -> bool {
    document.get_dictionary(widget_id).is_ok_and(|widget| {
        let state = widget.get_deref(b"AS", document).and_then(Object::as_name);
        has_valid_normal_appearance(document, widget)
            // An unchecked button may store pictures for its other states only.
            || state.unwrap_or(b"Off") == b"Off"
                && action_dictionary(document, widget, b"AP")
                    .and_then(|pictures| action_dictionary(document, pictures, b"N"))
                    .is_some_and(|states| {
                        states.iter().any(|(_, state)| {
                            deref_local(document, state).is_some_and(|o| o.as_stream().is_ok())
                        })
                    })
    })
}

fn rewrite_da_if_changed<'a>(
    object: &Object,
    rename: impl Fn(&[u8]) -> Option<&'a [u8]>,
) -> Option<Object> {
    let Object::String(bytes, fmt) = object else {
        return None;
    };
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let decoded = lopdf::decode_text_string(object).ok()?;
        let rewritten = rewrite_da_font_names(decoded.as_bytes(), rename)?;
        return Some(Object::String(rewritten, StringFormat::Literal));
    }
    let rewritten = rewrite_da_font_names(bytes, rename)?;
    Some(Object::String(rewritten, *fmt))
}

enum DaToken {
    Name {
        start: usize,
        end: usize,
        decoded: Vec<u8>,
    },
    Number,
    Other,
}

fn is_pdf_da_whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | b'\0' | b'\x0C')
}

fn is_pdf_da_regular(byte: u8) -> bool {
    !b" \t\n\r\0\x0C()<>[]{}/%".contains(&byte)
}

fn is_pdf_da_number(token: &[u8]) -> bool {
    let bytes = match token.first() {
        Some(b'+' | b'-') => &token[1..],
        _ => token,
    };
    if bytes.is_empty() {
        return false;
    }
    let mut saw_digit = false;
    let mut saw_dot = false;
    for &byte in bytes {
        if byte.is_ascii_digit() {
            saw_digit = true;
        } else if byte == b'.' && !saw_dot {
            saw_dot = true;
        } else {
            return false;
        }
    }
    saw_digit
}

fn encode_pdf_name_token(name: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(name.len() + 1);
    out.push(b'/');
    for &byte in name {
        if (0x21..=0x7E).contains(&byte) && !b"()<>[]{}/%#".contains(&byte) {
            out.push(byte);
        } else {
            out.extend_from_slice(format!("#{byte:02X}").as_bytes());
        }
    }
    out
}

fn skip_da_literal_string(bytes: &[u8], mut pos: usize) -> usize {
    let mut depth = 0usize;
    while pos < bytes.len() {
        match bytes[pos] {
            b'\\' => pos = (pos + 2).min(bytes.len()),
            b'(' => {
                depth += 1;
                pos += 1;
            }
            b')' => {
                depth = depth.saturating_sub(1);
                pos += 1;
                if depth == 0 {
                    break;
                }
            }
            _ => pos += 1,
        }
    }
    pos
}

fn skip_da_hex_string(bytes: &[u8], mut pos: usize) -> usize {
    pos += 1;
    while pos < bytes.len() {
        if bytes[pos] == b'>' {
            return pos + 1;
        }
        pos += 1;
    }
    pos
}

fn skip_da_compound(bytes: &[u8], mut pos: usize, open: u8) -> usize {
    let mut array_depth = usize::from(open == b'[');
    let mut dict_depth = usize::from(open == b'<');
    pos += if open == b'<' { 2 } else { 1 };
    while pos < bytes.len() && (array_depth > 0 || dict_depth > 0) {
        match bytes[pos] {
            b'%' => {
                while pos < bytes.len() && !matches!(bytes[pos], b'\r' | b'\n') {
                    pos += 1;
                }
            }
            b'(' => pos = skip_da_literal_string(bytes, pos),
            b'<' if bytes.get(pos + 1) == Some(&b'<') => {
                dict_depth += 1;
                pos += 2;
            }
            b'>' if bytes.get(pos + 1) == Some(&b'>') && dict_depth > 0 => {
                dict_depth -= 1;
                pos += 2;
            }
            b'<' => pos = skip_da_hex_string(bytes, pos),
            b'[' => {
                array_depth += 1;
                pos += 1;
            }
            b']' if array_depth > 0 => {
                array_depth -= 1;
                pos += 1;
            }
            _ => pos += 1,
        }
    }
    pos
}

/// Parses default-appearance (`/DA`) PDF content-stream syntax and rewrites
/// only the font name operand of `Tf` operators. Escaped `#XX` PDF names are
/// decoded before lookup. All other operands, string contents, comments and
/// whitespace are preserved verbatim.
pub(crate) fn rewrite_da_font_names<'a>(
    bytes: &[u8],
    rename: impl Fn(&[u8]) -> Option<&'a [u8]>,
) -> Option<Vec<u8>> {
    let mut operands: Vec<DaToken> = Vec::new();
    let mut replacements: Vec<(usize, usize, Vec<u8>)> = Vec::new();
    let mut pos = 0usize;

    while pos < bytes.len() {
        let byte = bytes[pos];
        if is_pdf_da_whitespace(byte) {
            pos += 1;
            continue;
        }
        if byte == b'%' {
            while pos < bytes.len() && !matches!(bytes[pos], b'\r' | b'\n') {
                pos += 1;
            }
            continue;
        }
        if byte == b'(' {
            pos = skip_da_literal_string(bytes, pos);
            operands.push(DaToken::Other);
            continue;
        }
        if byte == b'<' && bytes.get(pos + 1) == Some(&b'<') {
            pos = skip_da_compound(bytes, pos, b'<');
            operands.push(DaToken::Other);
            continue;
        }
        if byte == b'<' {
            pos = skip_da_hex_string(bytes, pos);
            operands.push(DaToken::Other);
            continue;
        }
        if byte == b'[' {
            pos = skip_da_compound(bytes, pos, b'[');
            operands.push(DaToken::Other);
            continue;
        }
        if byte == b'/' {
            let start = pos;
            pos += 1;
            let mut decoded = Vec::new();
            while pos < bytes.len() && is_pdf_da_regular(bytes[pos]) {
                if bytes[pos] == b'#' {
                    if let Some(hex) = bytes.get(pos + 1..pos + 3) {
                        if let Some(val) = std::str::from_utf8(hex)
                            .ok()
                            .filter(|s| s.bytes().all(|d| d.is_ascii_hexdigit()))
                            .and_then(|s| u8::from_str_radix(s, 16).ok())
                        {
                            decoded.push(val);
                            pos += 3;
                            continue;
                        }
                    }
                    decoded.push(b'#');
                    pos += 1;
                } else {
                    decoded.push(bytes[pos]);
                    pos += 1;
                }
            }
            operands.push(DaToken::Name {
                start,
                end: pos,
                decoded,
            });
            continue;
        }
        if !is_pdf_da_regular(byte) {
            pos += 1;
            continue;
        }
        let start = pos;
        while pos < bytes.len() && is_pdf_da_regular(bytes[pos]) {
            pos += 1;
        }
        let token = &bytes[start..pos];
        if is_pdf_da_number(token) {
            operands.push(DaToken::Number);
        } else if matches!(token, b"true" | b"false" | b"null") {
            operands.push(DaToken::Other);
        } else {
            if token == b"Tf" && operands.len() >= 2 {
                if let (
                    Some(DaToken::Name {
                        start: name_start,
                        end: name_end,
                        decoded,
                    }),
                    Some(DaToken::Number),
                ) = (operands.get(operands.len() - 2), operands.last())
                {
                    if let Some(new_name) = rename(decoded) {
                        replacements.push((
                            *name_start,
                            *name_end,
                            encode_pdf_name_token(new_name),
                        ));
                    }
                }
            }
            operands.clear();
        }
    }

    if replacements.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut cursor = 0usize;
    for (start, end, replacement) in replacements {
        out.extend_from_slice(&bytes[cursor..start]);
        out.extend_from_slice(&replacement);
        cursor = end;
    }
    out.extend_from_slice(&bytes[cursor..]);
    Some(out)
}

impl crate::split_catalog::split_forms::FieldWalk {
    pub(crate) fn original_answers(&self, source: &Document) -> Result<HashSet<ObjectId>> {
        if let Some(form) = action_dictionary(source, source.catalog()?, b"AcroForm") {
            if form.has(b"XFA") && !matches!(form.get_deref(b"XFA", source)?, Object::Null) {
                return Err("Cannot omit form answers from XFA".into());
            }
        }
        answer_objects(source, self.original.iter().copied())
    }

    pub(crate) fn omitted_answers(
        self,
        target: &mut Document,
        original: HashSet<ObjectId>,
        copy: impl FnMut(ObjectId) -> Option<ObjectId>,
    ) -> Result<HashSet<ObjectId>> {
        // Check ancestors before clearing any child overrides.
        for (id, radio, unique) in self.affected.into_iter().rev() {
            reconcile_answers(target, id, radio, unique)?;
        }
        let retained = answer_objects(target, self.kept.values().copied())?;
        Ok(self
            .original
            .into_iter()
            .filter(|id| !self.kept.contains_key(id))
            .chain(original)
            .filter_map(copy)
            .filter(|id| !retained.contains(id))
            .collect())
    }
}

pub(crate) fn verify_omitted_answers(target: &Document, omitted: &HashSet<ObjectId>) -> Result<()> {
    if omitted.iter().any(|id| target.objects.contains_key(id)) {
        return Err("Cannot omit form answers linked elsewhere".into());
    }
    Ok(())
}

fn reconcile_answers(doc: &mut Document, id: ObjectId, radio: bool, unique: bool) -> Result<()> {
    for key in [b"V".as_slice(), b"DV", b"RV"] {
        let field = doc.get_dictionary(id)?;
        let (Ok(value), Ok(kids)) = (field.get(key), field.get(b"Kids")) else {
            continue;
        };
        let mut widgets = Vec::new();
        let mut used = false;
        let mut unknown = false;
        for (item, child) in split_forms::inheriting_leaves(doc, kids.as_array()?, key)? {
            if !radio {
                used = true;
                break;
            }
            if child
                .get_deref(b"Subtype", doc)
                .and_then(Object::as_name)
                .ok()
                != Some(b"Widget")
            {
                continue;
            }
            let answer = doc.resolved(value)?.as_name()?;
            // Several widgets can offer the same export. Only the selected one
            // proves a current answer. Defaults need only an available option.
            let state = child.get_deref(b"AS", doc).and_then(Object::as_name).ok();
            let normal = action_dictionary(doc, child, b"AP")
                .and_then(|ap| action_dictionary(doc, ap, b"N"));
            let matches = match (key, state, normal) {
                (b"V", Some(state), _) => state == answer,
                (b"V", None, Some(options)) if !unique && options.has(answer) => {
                    unknown = true;
                    false
                }
                (_, _, Some(options)) => options.has(answer),
                (_, Some(state), _) if state != b"Off" => state == answer,
                _ => {
                    unknown = true;
                    false
                }
            };
            if matches || answer == b"Off" {
                used = true;
                break;
            }
            widgets.push(item.as_reference()?);
        }
        if !used {
            if unknown {
                return Err("Cannot omit form answers with unknown radio options".into());
            }
            if key == b"V" {
                for widget in widgets {
                    doc.get_dictionary_mut(widget)?.set("AS", "Off");
                }
            }
            let ancestors = std::iter::successors(
                action_dictionary(doc, doc.get_dictionary(id)?, b"Parent"),
                |p| action_dictionary(doc, p, b"Parent"),
            );
            if radio && key != b"RV" && ancestors.take(256).any(|p| p.has(key)) {
                doc.get_dictionary_mut(id)?.set(key.to_vec(), "Off");
            } else {
                doc.get_dictionary_mut(id)?.remove(key);
            }
        }
    }
    Ok(())
}

// Follow the answers and appearance states, stopping at streams. Their
// resource dictionaries (fonts, images, etc.) can be shared by other pages.
fn answer_objects(
    doc: &Document,
    fields: impl Iterator<Item = ObjectId>,
) -> Result<HashSet<ObjectId>> {
    let mut owned = HashSet::new();
    let mut pending = Vec::new();
    for id in fields {
        let field = doc.get_dictionary(id)?;
        for key in [b"V".as_slice(), b"DV", b"RV", b"AP"] {
            pending.extend(field.get(key).ok());
        }
    }
    let mut remaining = crate::catalog::CATALOG_WALK_NODE_LIMIT;
    while let Some(item) = pending.pop() {
        remaining = remaining
            .checked_sub(1)
            .ok_or("Cannot omit form answers beyond traversal limit")?;
        let (id, value) = doc.dereference(item)?;
        if id.is_some_and(|id| !owned.insert(id)) {
            continue;
        }
        match value {
            Object::Array(items) => pending.extend(items),
            Object::Dictionary(dict) => pending.extend(dict.iter().map(|(_, v)| v)),
            _ => {}
        }
    }
    Ok(owned)
}

/// Select field nodes in catalog order, visiting shared children only once.
fn form_nodes(source: &Document, select: impl Fn(&Dictionary, bool) -> bool) -> Vec<ObjectId> {
    let Some(roots) = source
        .catalog()
        .ok()
        .and_then(|catalog| action_dictionary(source, catalog, b"AcroForm"))
        .and_then(|form| {
            deref_local(source, form.get(b"Fields").ok()?)?
                .as_array()
                .ok()
        })
    else {
        return Vec::new();
    };
    let mut pending: Vec<_> = roots.iter().rev().collect();
    let mut walk = crate::catalog::CatalogWalkState::new();
    let mut selected = Vec::new();
    while let Some(item) = pending.pop() {
        if !walk.enter(item) {
            continue;
        }
        let Ok(id) = item.as_reference() else {
            continue;
        };
        let Ok(field) = source.get_dictionary(id) else {
            continue;
        };
        let kids = field
            .get(b"Kids")
            .ok()
            .and_then(|v| deref_local(source, v)?.as_array().ok())
            .map(Vec::as_slice)
            .unwrap_or_default();
        if select(field, kids.is_empty()) {
            selected.push(id);
        }
        pending.extend(kids.iter().rev());
    }
    selected
}

/// A field's /Parent chain must end and specify a field type.
fn field_root_chain(source: &Document, field: ObjectId) -> Option<(ObjectId, Vec<ObjectId>)> {
    let (mut id, mut seen, mut chain, mut typed) = (field, HashSet::new(), Vec::new(), false);
    loop {
        let field = source.get_dictionary(id).ok().filter(|_| seen.insert(id))?;
        chain.push(id);
        typed |= matches!(field.get_deref(b"FT", source), Ok(Object::Name(_)));
        match field.get(b"Parent") {
            Ok(parent) => id = deref_local_with_id(source, parent)?.0?,
            Err(_) => return typed.then_some((id, chain)),
        }
    }
}

/// Labels each output page as its source labels it, in the fewest ranges: a
/// page continues the range before it when it shows that range's style and
/// prefix and, with a style, the next number. Pages of a source without a
/// label tree, or a later source whose tree has no valid ranges, keep their
/// numbers there, except that inserted pages join the range they land in, which
/// keeps counting past them. With no tree in any source the output has none.
fn set_subset_page_labels(
    target: &mut Document,
    sources: &[&Document],
    source_page_lists: &[&[ObjectId]],
    page_sequence: &[PageCloneSource],
    insertion: bool,
) -> Result<()> {
    let mut labelled = false;
    let mut labels = Vec::with_capacity(sources.len());
    for (index, (document, pages)) in sources.iter().zip(source_page_lists).enumerate() {
        let source_count = u32::try_from(pages.len())?;
        let mut ranges = match document.catalog()?.get(b"PageLabels") {
            Ok(tree) => {
                labelled = true;
                read_page_label_ranges(*document, tree, source_count)?
            }
            Err(_) => Vec::new(),
        };
        let continues_previous = insertion && index > 0 && ranges.is_empty();
        add_implicit_default_page_label_range(&mut ranges, source_count);
        let indices = pages
            .iter()
            .enumerate()
            .map(|(page_index, &id)| (id, page_index as u32))
            .collect::<HashMap<_, _>>();
        labels.push((ranges, indices, continues_previous));
    }
    if !labelled {
        return Ok(());
    }
    let mut ranges: Vec<PageLabelRange> = Vec::new();
    let mut previous_number = 0u32;
    let mut previous_source = None;
    for (output_index, page) in page_sequence.iter().enumerate() {
        let (source_ranges, indices, continues_previous) = &labels[page.document_index];
        if *continues_previous && !ranges.is_empty() {
            previous_number = previous_number
                .checked_add(1)
                .ok_or("Page label number overflow")?;
            continue;
        }
        let index = *indices
            .get(&page.page_id)
            .ok_or("Page-label source page was not found")?;
        let range =
            &source_ranges[source_ranges.partition_point(|range| range.page_index <= index) - 1];
        // The page after the previous one of its source range keeps counting
        // past the pages that joined that range between them.
        let number = if range.style.is_none() {
            1
        } else if previous_source
            == Some((page.document_index, range.page_index, index.wrapping_sub(1)))
        {
            previous_number
                .checked_add(1)
                .ok_or("Page label number overflow")?
        } else {
            range
                .start
                .unwrap_or(1)
                .checked_add(index - range.page_index)
                .ok_or("Page label number overflow")?
        };
        previous_source = Some((page.document_index, range.page_index, index));
        let prefix = range.prefix.clone().unwrap_or_default();
        let continues = ranges.last().is_some_and(|last| {
            last.style == range.style
                && last.prefix == prefix
                && (range.style.is_none() || previous_number.checked_add(1) == Some(number))
        });
        if !continues {
            ranges.push(PageLabelRange {
                start_page: output_index as u32 + 1,
                style: range.style.clone(),
                prefix,
                start_number: number,
            });
        }
        previous_number = number;
    }
    set_page_labels(
        target,
        &PageLabelsMutation {
            total_pages: page_sequence.len() as u32,
            ranges,
        },
        false,
    )
}

impl PageCloneContext<'_> {
    fn materialize_source_page(
        &mut self,
        source_index: usize,
        page_id: ObjectId,
    ) -> Result<Dictionary> {
        let source_doc = *self
            .sources
            .get(source_index)
            .ok_or("Missing source PDF for page clone")?;
        let source_view = DocumentWithSpellings::new(
            source_doc,
            self.source_reals.get(source_index).copied().flatten(),
        );
        let mut page = source_view.dictionary(page_id)?.clone();
        let inherited = &mut self.inherited_pages[source_index];
        if inherited.is_none() {
            *inherited = crate::page_geometry::PageTreeInheritedMap::build(&source_view).ok();
        }
        match inherited {
            Some(map) => map.materialize_page_properties(
                &source_view,
                page_id,
                &mut page,
                &mut self.geometry_caches[source_index],
            )?,
            None => materialize_inherited_page_properties(&source_view, page_id, &mut page, None)?,
        }
        Ok(page)
    }

    fn clone_overlay_page(
        &mut self,
        source: PageCloneSource,
        named_destinations: &crate::internal_destinations::NamedDestinations<'_>,
    ) -> Result<ObjectId> {
        if self
            .completed_pages
            .contains(&(source.document_index, source.page_id))
        {
            return self
                .object_map
                .get(&(source.document_index, source.page_id))
                .copied()
                .ok_or_else(|| "Completed browser page has no object ID".into());
        }

        let new_page_id = *self
            .object_map
            .entry((source.document_index, source.page_id))
            .or_insert_with(|| self.target.new_object_id());

        let mut page = self.materialize_source_page(source.document_index, source.page_id)?;
        page.remove(b"Parent");
        page.set("Type", "Page");

        let cloned_page = self.clone_direct_references_resolving_names(
            source.document_index,
            Object::Dictionary(page),
            named_destinations,
        )?;
        self.drain_pending_objects_resolving_names(named_destinations)?;
        let mut cloned_page = cloned_page
            .as_dict()
            .cloned()
            .map_err(|_| "Cloned page object was not a dictionary")?;
        cloned_page.set("Parent", self.pages_id);
        self.target
            .objects
            .insert(new_page_id, Object::Dictionary(cloned_page));
        self.completed_pages
            .insert((source.document_index, source.page_id));
        Ok(new_page_id)
    }

    fn drain_pending_objects_resolving_names(
        &mut self,
        named_destinations: &crate::internal_destinations::NamedDestinations<'_>,
    ) -> Result<()> {
        while let Some((source_index, object_id, new_id)) = self.pending_objects.pop() {
            let object = self.source(source_index)?.get_object(object_id)?.clone();
            let cloned_object = self.clone_direct_references_resolving_names(
                source_index,
                object,
                named_destinations,
            )?;
            self.target.objects.insert(new_id, cloned_object);
        }
        Ok(())
    }

    fn clone_direct_references_resolving_names(
        &mut self,
        source_index: usize,
        object: Object,
        named_destinations: &crate::internal_destinations::NamedDestinations<'_>,
    ) -> Result<Object> {
        let source = self.sources[source_index];
        map_overlay_object_references(object, source, named_destinations, &mut |object_id| {
            if self.is_unretained_page_tree_object(source_index, object_id)? {
                Ok(Object::Null)
            } else {
                Ok(Object::Reference(
                    self.map_indirect_object(source_index, object_id),
                ))
            }
        })
    }

    pub(crate) fn clone_page(&mut self, source: PageCloneSource) -> Result<ObjectId> {
        if self
            .completed_pages
            .contains(&(source.document_index, source.page_id))
        {
            return self
                .object_map
                .get(&(source.document_index, source.page_id))
                .copied()
                .ok_or_else(|| "Completed browser page has no object ID".into());
        }

        let new_page_id = *self
            .object_map
            .entry((source.document_index, source.page_id))
            .or_insert_with(|| self.target.new_object_id());

        let mut page = self.materialize_source_page(source.document_index, source.page_id)?;
        page.remove(b"Parent");
        page.set("Type", "Page");

        let cloned_page =
            self.clone_object_references(source.document_index, Object::Dictionary(page))?;
        let mut cloned_page = cloned_page
            .as_dict()
            .cloned()
            .map_err(|_| "Cloned page object was not a dictionary")?;
        cloned_page.set("Parent", self.pages_id);
        self.target
            .objects
            .insert(new_page_id, Object::Dictionary(cloned_page));
        self.completed_pages
            .insert((source.document_index, source.page_id));
        Ok(new_page_id)
    }

    /// Clones one indirect object and every object it reaches.
    pub(crate) fn clone_indirect_object(
        &mut self,
        source_index: usize,
        object_id: ObjectId,
    ) -> Result<ObjectId> {
        let new_id = self.map_indirect_object(source_index, object_id);
        self.drain_pending_objects()?;
        Ok(new_id)
    }

    /// Clones a direct object and every indirect object it reaches.
    pub(crate) fn clone_object_references(
        &mut self,
        source_index: usize,
        object: Object,
    ) -> Result<Object> {
        let cloned = self.clone_direct_references(source_index, object)?;
        self.drain_pending_objects()?;
        Ok(cloned)
    }

    // A reference takes its target id at once and its object later, from a
    // worklist, so a long chain such as an outline's /Next links cannot
    // exhaust the stack the way recursing through each link did.
    fn map_indirect_object(&mut self, source_index: usize, object_id: ObjectId) -> ObjectId {
        // A selector and the field it names must resolve to the same copy.
        let object_id = self.sources[source_index]
            .dereference(&Object::Reference(object_id))
            .ok()
            .and_then(|(id, _)| id)
            .unwrap_or(object_id);
        if let Some(new_id) = self.object_map.get(&(source_index, object_id)) {
            return *new_id;
        }
        let new_id = self.target.new_object_id();
        self.object_map.insert((source_index, object_id), new_id);
        self.pending_objects.push((source_index, object_id, new_id));
        new_id
    }

    fn drain_pending_objects(&mut self) -> Result<()> {
        while let Some((source_index, object_id, new_id)) = self.pending_objects.pop() {
            let object = self.source(source_index)?.get_object(object_id)?.clone();
            let cloned_object = self.clone_direct_references(source_index, object)?;
            self.target.objects.insert(new_id, cloned_object);
        }
        Ok(())
    }

    fn clone_action_payload(&mut self, source_index: usize, object: Object) -> Result<Object> {
        let cloned = self.clone_action_payload_direct(source_index, object)?;
        self.drain_pending_objects()?;
        Ok(cloned)
    }

    fn clone_action_payload_direct(
        &mut self,
        source_index: usize,
        object: Object,
    ) -> Result<Object> {
        match object {
            Object::Dictionary(mut dict) => {
                let is_goto = dict
                    .get(b"S")
                    .ok()
                    .and_then(|s| deref_local(self.sources[source_index], s))
                    .and_then(|s| s.as_name().ok())
                    == Some(b"GoTo");
                for (key, value) in dict.iter_mut() {
                    if is_goto && key.as_slice() == b"D" {
                        // Already remapped to output page IDs (or retained primary name).
                        continue;
                    }
                    let owned = std::mem::replace(value, Object::Null);
                    *value = if key.as_slice() == b"Next" {
                        self.clone_action_payload_direct(source_index, owned)?
                    } else {
                        self.clone_direct_references(source_index, owned)?
                    };
                }
                Ok(Object::Dictionary(dict))
            }
            Object::Array(mut items) => {
                for item in &mut items {
                    let owned = std::mem::replace(item, Object::Null);
                    *item = self.clone_action_payload_direct(source_index, owned)?;
                }
                Ok(Object::Array(items))
            }
            other => self.clone_direct_references(source_index, other),
        }
    }

    fn remap_subset_action(
        &mut self,
        source_index: usize,
        action: &Object,
    ) -> Result<Option<Object>> {
        let expand_names = source_index > 0;
        let remapped = {
            let source_doc = self.sources[source_index];
            let named = &self.named_destinations[source_index];
            let retained = &self.retained_pages[source_index];
            remap_action_root(
                source_doc,
                action,
                &mut |dest| {
                    Ok(named.remap_local_subset(
                        dest,
                        &|id| retained.get(&id).copied(),
                        expand_names,
                    ))
                },
                &mut |val| Ok(val.clone()),
            )?
        };
        match remapped {
            Some(remapped) => Ok(Some(
                self.clone_action_payload_direct(source_index, remapped)?,
            )),
            None => Ok(None),
        }
    }

    fn remap_subset_aa(
        &mut self,
        source_index: usize,
        aa_obj: &Object,
    ) -> Result<Option<Dictionary>> {
        let Some(aa_dict) = deref_local(self.sources[source_index], aa_obj)
            .and_then(|obj| obj.as_dict().ok())
            .cloned()
        else {
            return Ok(None);
        };
        let mut mapped = Dictionary::new();
        for (event_key, action_obj) in aa_dict.iter() {
            if let Some(remapped) = self.remap_subset_action(source_index, action_obj)? {
                mapped.set(event_key.clone(), remapped);
            }
        }
        Ok((!mapped.is_empty()).then_some(mapped))
    }

    fn clone_direct_references(&mut self, source_index: usize, object: Object) -> Result<Object> {
        // `/Annots` may hold its link and widget dictionaries inline.
        if let Object::Array(items) = object {
            return items
                .into_iter()
                .map(|item| self.clone_direct_references(source_index, item))
                .collect::<Result<Vec<_>>>()
                .map(Object::Array);
        }
        if let Object::Dictionary(dict) = object {
            let source_doc = self.sources[source_index];
            let subtype = dict
                .get(b"Subtype")
                .ok()
                .and_then(|v| deref_local(source_doc, v))
                .and_then(|v| v.as_name().ok());
            let obj_type = dict
                .get(b"Type")
                .ok()
                .and_then(|v| deref_local(source_doc, v))
                .and_then(|v| v.as_name().ok());
            let is_link = subtype == Some(b"Link");
            let is_widget = subtype == Some(b"Widget");
            let is_widget_or_page = is_widget || obj_type == Some(b"Page");
            if is_link || is_widget_or_page {
                let mut rebuilt = Dictionary::new();
                for (key, value) in dict.into_iter() {
                    if is_link && key.as_slice() == b"Dest" {
                        let expand_names = source_index > 0;
                        let named = &self.named_destinations[source_index];
                        let retained = &self.retained_pages[source_index];
                        if let Some(remapped) = named.remap_local_subset(
                            &value,
                            &|id| retained.get(&id).copied(),
                            expand_names,
                        ) {
                            rebuilt.set(key, remapped);
                        }
                        continue;
                    }
                    if (is_link || is_widget) && key.as_slice() == b"A" {
                        if let Some(remapped) = self.remap_subset_action(source_index, &value)? {
                            rebuilt.set(key, remapped);
                        }
                        continue;
                    }
                    if key.as_slice() == b"AA" {
                        if let Some(remapped) = self.remap_subset_aa(source_index, &value)? {
                            rebuilt.set(key, Object::Dictionary(remapped));
                        }
                        continue;
                    }
                    let mapped = self.clone_direct_references(source_index, value)?;
                    rebuilt.set(key, mapped);
                }
                return Ok(Object::Dictionary(rebuilt));
            }
            return map_page_object_references(Object::Dictionary(dict), None, &mut |object_id| {
                if self.is_unretained_page_tree_object(source_index, object_id)? {
                    Ok(Object::Null)
                } else {
                    Ok(Object::Reference(
                        self.map_indirect_object(source_index, object_id),
                    ))
                }
            });
        }
        map_page_object_references(object, None, &mut |object_id| {
            if self.is_unretained_page_tree_object(source_index, object_id)? {
                Ok(Object::Null)
            } else {
                Ok(Object::Reference(
                    self.map_indirect_object(source_index, object_id),
                ))
            }
        })
    }

    /// Catalog metadata such as outlines can point at pages the operation
    /// removed. Cloning one would drag its `Parent` chain and every sibling
    /// page back into the output, so unretained page-tree objects become null.
    fn is_unretained_page_tree_object(
        &self,
        source_index: usize,
        object_id: ObjectId,
    ) -> Result<bool> {
        if self.object_map.contains_key(&(source_index, object_id)) {
            return Ok(false);
        }
        Ok(self
            .source(source_index)?
            .get_dictionary(object_id)
            .is_ok_and(is_page_tree_node))
    }

    pub(crate) fn source(&self, source_index: usize) -> Result<&Document> {
        self.sources
            .get(source_index)
            .copied()
            .ok_or_else(|| format!("Invalid PDF source index {source_index}").into())
    }
}

fn is_page_tree_node(dictionary: &Dictionary) -> bool {
    matches!(
        dictionary.get(b"Type").and_then(Object::as_name),
        Ok(b"Page" | b"Pages")
    )
}

/// Walk direct containers for overlay extraction, resolving named destinations
/// anywhere in the annotation/action graph (including nested `/Next` GoTo actions)
/// before mapping page references, mutating containers in place without cloning.
fn map_overlay_object_references_in_place(
    object: &mut Object,
    source: &Document,
    named_destinations: &crate::internal_destinations::NamedDestinations<'_>,
    reference: &mut impl FnMut(ObjectId) -> Result<Object>,
) -> Result<()> {
    match object {
        Object::Reference(id) => {
            *object = reference(*id)?;
            Ok(())
        }
        Object::Array(items) => {
            for item in items {
                map_overlay_object_references_in_place(
                    item,
                    source,
                    named_destinations,
                    reference,
                )?;
            }
            Ok(())
        }
        Object::Dictionary(_) | Object::Stream(_) => {
            let dictionary = match object {
                Object::Dictionary(dictionary) => dictionary,
                Object::Stream(stream) => &mut stream.dict,
                _ => unreachable!(),
            };
            let is_goto = dictionary
                .get(b"S")
                .ok()
                .and_then(|value| source.dereference(value).ok())
                .and_then(|(_, value)| value.as_name().ok())
                == Some(b"GoTo");
            let dest_key = if is_goto {
                b"D".as_slice()
            } else {
                b"Dest".as_slice()
            };
            if let Ok(destination) = dictionary.get(dest_key) {
                let is_named = source
                    .dereference(destination)
                    .ok()
                    .is_some_and(|(_, value)| {
                        matches!(value, Object::Name(_) | Object::String(_, _))
                    });
                if is_named {
                    if let Ok(Some(explicit)) = named_destinations.resolve(destination) {
                        dictionary.set(dest_key, Object::Array(explicit));
                    }
                }
            }
            for (_, value) in dictionary.iter_mut() {
                map_overlay_object_references_in_place(
                    value,
                    source,
                    named_destinations,
                    reference,
                )?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn map_overlay_object_references(
    mut object: Object,
    source: &Document,
    named_destinations: &crate::internal_destinations::NamedDestinations<'_>,
    reference: &mut impl FnMut(ObjectId) -> Result<Object>,
) -> Result<Object> {
    map_overlay_object_references_in_place(&mut object, source, named_destinations, reference)?;
    Ok(object)
}

fn map_page_object_references_in_place(
    object: &mut Object,
    imported: Option<&Document>,
    reference: &mut impl FnMut(ObjectId) -> Result<Object>,
) -> Result<()> {
    match object {
        Object::Reference(id) => {
            *object = reference(*id)?;
            Ok(())
        }
        Object::Array(items) => {
            for item in items {
                map_page_object_references_in_place(item, imported, reference)?;
            }
            Ok(())
        }
        Object::Dictionary(_) | Object::Stream(_) => {
            let dictionary = match object {
                Object::Dictionary(dictionary) => dictionary,
                Object::Stream(stream) => &mut stream.dict,
                _ => unreachable!(),
            };
            // Imported names belong to the source catalog, which is not copied.
            // Resolve them before mapping page identities, including inline links
            // and actions, so a destination catalog's same name cannot capture them.
            if let Some(source) = imported {
                let key = if dictionary.get(b"S").and_then(Object::as_name).ok() == Some(b"GoTo") {
                    b"D".as_slice()
                } else {
                    b"Dest".as_slice()
                };
                if let Ok(destination) = dictionary.get(key) {
                    let destination =
                        crate::internal_destinations::resolve_destination(source, destination)?
                            .ok_or(
                                "Browser insertion cannot resolve an imported named destination",
                            )?;
                    dictionary.set(key, Object::Array(destination));
                }
            }
            for (_, value) in dictionary.iter_mut() {
                map_page_object_references_in_place(value, imported, reference)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Walk direct containers only; each caller owns indirect-object identity.
pub(crate) fn map_page_object_references(
    mut object: Object,
    imported: Option<&Document>,
    reference: &mut impl FnMut(ObjectId) -> Result<Object>,
) -> Result<Object> {
    map_page_object_references_in_place(&mut object, imported, reference)?;
    Ok(object)
}

#[cfg(test)]
#[test]
fn page_subset_verify_batches_output_reads_with_range_cache() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingSource<'a> {
        bytes: &'a [u8],
        reads: AtomicUsize,
    }

    impl ByteSource for CountingSource<'_> {
        fn read_at(&self, offset: u64, buffer: &mut [u8]) -> std::io::Result<()> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            self.bytes.read_at(offset, buffer)
        }
        fn copy_range(
            &self,
            offset: u64,
            len: u64,
            output: &mut impl Write,
        ) -> std::io::Result<()> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            self.bytes.copy_range(offset, len, output)
        }
    }

    // Build a 100-page PDF so uncached verification would issue 200+ read_at calls.
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let mut kids = Vec::with_capacity(100);
    for _ in 0..100 {
        let content_id = doc.add_object(Stream::new(dictionary! {}, b"q Q".to_vec()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => content_id,
        });
        kids.push(Object::Reference(page_id));
    }
    doc.set_object(
        pages_id,
        dictionary! { "Type" => "Pages", "Count" => 100, "Kids" => kids },
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog);
    let mut input = Vec::new();
    doc.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
    doc.save_to(&mut input).unwrap();

    let sources = open_page_structure_sources([Ok((&input[..], input.len() as u64))]).unwrap();
    let subset = edit_page_structure(PageStructureEdit::Delete(&[1]), &sources).unwrap();
    let mut written = Vec::new();
    subset.write(&sources, &mut written).unwrap();

    let counting = CountingSource {
        bytes: &written,
        reads: AtomicUsize::new(0),
    };
    subset
        .verify(&sources, &counting, written.len() as u64)
        .unwrap();
    let reads = counting.reads.load(Ordering::Relaxed);
    assert!(
        reads <= 16,
        "expected RangeCacheSource to coalesce verify reads (<= 16), got {reads}"
    );
}
