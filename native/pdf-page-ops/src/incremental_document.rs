use super::*;
#[cfg(test)]
pub(crate) use crate::types::RawStreamSource;

/// Where a base read through the indexed reader reads the streams it left
/// unread: their byte ranges in its source.
/// Pairs an in-memory `Document` with optional retained decimal spellings from
/// its indexed `SourcePdf` so geometry reads can resolve exact `f64` values.
pub(crate) struct DocumentWithSpellings<'a> {
    document: &'a Document,
    reals: Option<&'a HashMap<ObjectId, RealSpellings>>,
}

impl<'a> DocumentWithSpellings<'a> {
    pub(crate) fn new(
        document: &'a Document,
        reals: Option<&'a HashMap<ObjectId, RealSpellings>>,
    ) -> Self {
        Self { document, reals }
    }
}

impl PdfObjectSource for DocumentWithSpellings<'_> {
    fn header_version(&self) -> Option<&str> {
        self.document.header_version()
    }

    fn stored_object(&self, object_id: ObjectId) -> Option<&Object> {
        self.document.stored_object(object_id)
    }

    fn page_ids(&self) -> BTreeMap<u32, ObjectId> {
        self.document.page_ids()
    }

    fn root_id(&self) -> Result<ObjectId> {
        self.document.root_id()
    }

    fn real_spelling(&self, id: ObjectId, path: &[u8], value: f32) -> Option<&str> {
        self.reals
            .and_then(|reals| lookup_real_spelling(reals, id, path, value))
    }

    fn has_real_spellings(&self) -> bool {
        self.reals.is_some()
    }
}

#[derive(Debug, Clone)]
pub(crate) struct IncrementalDocument {
    previous_len: u64,
    previous_last_byte: Option<u8>,
    /// The terminal cross-reference offset the appended revision names as `/Prev`.
    previous_xref_start: u64,
    pub(crate) previous_document: Document,
    pub(crate) unavailable_base_streams: HashSet<ObjectId>,
    pub(crate) base_reals: HashMap<ObjectId, RealSpellings>,
    pub(crate) pending_reals: HashMap<ObjectId, RealSpellings>,
    cleared_real_prefixes: HashMap<ObjectId, Vec<Box<[u8]>>>,
    has_base_reals: bool,
    /// Present only for a page-local load, which retains just the touched
    /// page dictionaries and their inherited-attribute ancestors, so it has no
    /// page tree to walk: the pages it located by number.
    pub(crate) located_pages: Option<LocatedPages>,
    pub(crate) preserve_trailer_id: bool,
    pub(crate) new_document: Document,
}

impl IncrementalDocument {
    pub(crate) fn from_document(
        document: Document,
        previous_len: u64,
        previous_last_byte: Option<u8>,
    ) -> Self {
        let new_document = Document::new_from_prev(&document);
        Self {
            previous_len,
            previous_last_byte,
            previous_xref_start: document.xref_start as u64,
            previous_document: document,
            unavailable_base_streams: HashSet::new(),
            base_reals: HashMap::new(),
            pending_reals: HashMap::new(),
            cleared_real_prefixes: HashMap::new(),
            has_base_reals: false,
            located_pages: None,
            preserve_trailer_id: false,
            new_document,
        }
    }

    #[cfg(test)]
    pub(crate) fn load(path: &Path) -> Result<Self> {
        let document = Document::load(path)?;
        let metadata = fs::metadata(path)?;
        let previous_last_byte = read_last_byte(path, metadata.len())?;
        Ok(Self::from_document(
            document,
            metadata.len(),
            previous_last_byte,
        ))
    }

    /// The base of an append read through the indexed reader, whose streams
    /// `unread` stay in the file. Each stands in as its dictionary with no bytes
    /// at position 0, and is unavailable until read: never mistaken for an empty
    /// stream. Offsets stay `u64`, so a base past 4 GiB keeps its `/Prev` on
    /// wasm32 too.
    pub(crate) fn from_indexed_document(
        mut document: Document,
        previous_len: u64,
        previous_last_byte: Option<u8>,
        previous_xref_start: u64,
        unread: impl IntoIterator<Item = ObjectId>,
        reals: HashMap<ObjectId, RealSpellings>,
    ) -> Result<Self> {
        let mut unavailable_base_streams = HashSet::new();
        for id in unread {
            if let Ok(Object::Stream(stream)) = document.get_object_mut(id) {
                stream.start_position = Some(0);
                unavailable_base_streams.insert(id);
            }
        }
        document.xref_start = 0;
        let mut incremental = Self::from_document(document, previous_len, previous_last_byte);
        incremental.previous_xref_start = previous_xref_start;
        incremental
            .new_document
            .trailer
            .set("Prev", i64::try_from(previous_xref_start)?);
        incremental.unavailable_base_streams = unavailable_base_streams;
        incremental.base_reals = reals;
        incremental.has_base_reals = true;
        Ok(incremental)
    }

    pub(crate) fn offset_after(&self, bytes_len: usize) -> Result<u64> {
        self.previous_len
            .checked_add(u64::try_from(bytes_len)?)
            .ok_or_else(|| "Incremental PDF offset overflow".into())
    }

    pub(crate) fn real_spelling(&self, id: ObjectId, path: &[u8], value: f32) -> Option<&str> {
        if let Some(text) = lookup_real_spelling(&self.pending_reals, id, path, value) {
            return Some(text);
        }
        if self
            .cleared_real_prefixes
            .get(&id)
            .is_some_and(|prefixes| prefixes.iter().any(|prefix| path.starts_with(prefix)))
        {
            return None;
        }
        lookup_real_spelling(&self.base_reals, id, path, value)
    }

    pub(crate) fn record_real_spellings(
        &mut self,
        id: ObjectId,
        prefix: &[u8],
        entries: Vec<RealSpellingEntry>,
    ) {
        if let Some(existing) = self.pending_reals.get_mut(&id) {
            existing.retain(|path, _| !path.starts_with(prefix));
            if existing.is_empty() {
                self.pending_reals.remove(&id);
            }
        }
        let cleared = self.cleared_real_prefixes.entry(id).or_default();
        if !cleared.iter().any(|existing| existing.as_ref() == prefix) {
            cleared.push(prefix.into());
        }
        if !entries.is_empty() {
            let map = self.pending_reals.entry(id).or_default();
            for (path, bits, text) in entries {
                map.insert(path, (bits, text));
            }
        }
    }

    /// Advances this append base in place after `revision_bytes` has been
    /// written and verified, updating only the objects written in the revision
    /// (O(batch) instead of rescanning every untouched base stream).
    pub(crate) fn advance_verified_revision(
        &mut self,
        new_len: u64,
        new_last_byte: Option<u8>,
        new_xref_start: u64,
        wrote_xref_stream: bool,
    ) -> Result<()> {
        let pending = std::mem::take(&mut self.new_document);
        let combined_max_id = pending.max_id.max(self.previous_document.max_id);
        let next_max_id = if wrote_xref_stream {
            combined_max_id
                .checked_add(1)
                .ok_or("PDF object number overflow")?
        } else {
            combined_max_id
        };
        self.previous_document.max_id = next_max_id;
        self.previous_document.reference_table = lopdf::xref::Xref::new(
            next_max_id.saturating_add(1),
            if wrote_xref_stream {
                lopdf::xref::XrefType::CrossReferenceStream
            } else {
                lopdf::xref::XrefType::CrossReferenceTable
            },
        );
        let mut pending_reals = std::mem::take(&mut self.pending_reals);
        let mut cleared_prefixes = std::mem::take(&mut self.cleared_real_prefixes);
        for (object_id, mut object) in pending.objects {
            if !should_write_incremental_object(&object) {
                continue;
            }
            if let Some(prefixes) = cleared_prefixes.remove(&object_id) {
                if let Some(base) = self.base_reals.get_mut(&object_id) {
                    base.retain(|path, _| !prefixes.iter().any(|prefix| path.starts_with(prefix)));
                    if base.is_empty() {
                        self.base_reals.remove(&object_id);
                    }
                }
            }
            if let Some(entries) = pending_reals.remove(&object_id) {
                self.base_reals
                    .entry(object_id)
                    .or_default()
                    .extend(entries);
            }
            if let Object::Stream(ref mut stream) = object {
                stream.content.clear();
                stream.content.shrink_to_fit();
                stream.start_position = Some(0);
                self.unavailable_base_streams.insert(object_id);
            } else {
                self.unavailable_base_streams.remove(&object_id);
            }
            self.previous_document.objects.insert(object_id, object);
        }
        let mut next_trailer = pending.trailer;
        for key in [
            b"Prev".as_slice(),
            b"Size",
            b"Type",
            b"W",
            b"Index",
            b"Length",
            b"Filter",
            b"DecodeParms",
        ] {
            next_trailer.remove(key);
        }
        self.previous_document.trailer = next_trailer;
        self.previous_len = new_len;
        self.previous_last_byte = new_last_byte;
        self.previous_xref_start = new_xref_start;
        self.preserve_trailer_id = false;
        self.new_document = Document::new_from_prev(&self.previous_document);
        self.new_document
            .trailer
            .set("Prev", i64::try_from(new_xref_start)?);
        Ok(())
    }

    /// Discards pending changes in `new_document`, restoring a clean revision
    /// anchored at `previous_xref_start`.
    pub(crate) fn reset_pending_revision(&mut self) -> Result<()> {
        let previous_xref_start = self.previous_xref_start;
        self.pending_reals.clear();
        self.cleared_real_prefixes.clear();
        self.preserve_trailer_id = false;
        self.new_document = Document::new_from_prev(&self.previous_document);
        self.new_document
            .trailer
            .set("Prev", i64::try_from(previous_xref_start)?);
        Ok(())
    }

    /// Verifies that appending `revision_bytes` stays within the indexed
    /// reader's cumulative cross-reference section, offset, entry, and value
    /// limits, advancing `budget` on success.
    pub(crate) fn check_xref_budget(
        &self,
        budget: &mut crate::pdf_source::IndexedXrefBudget,
        revision_bytes: &[u8],
        expected_object_ids: &[ObjectId],
    ) -> Result<()> {
        if revision_bytes.is_empty() {
            return Ok(());
        }
        let new_xref_start = parse_number_after_last_marker(revision_bytes, b"startxref")
            .ok_or("Appended incremental revision is missing startxref")?;
        let was_xref_stream = matches!(
            self.get_prev_documents()
                .reference_table
                .cross_reference_type,
            lopdf::xref::XrefType::CrossReferenceStream
        );
        let wrote_xref_stream = was_xref_stream || new_xref_start > MAX_CLASSIC_XREF_OFFSET;
        let previous_objects = &self.get_prev_documents().objects;
        let new_objects = &self.new_document.objects;
        let mut new_object_numbers = 0usize;
        let mut net_value_delta = 0isize;
        let reopened_value_count = |object: &Object| -> isize {
            let stream_length_extra = usize::from(
                matches!(object, Object::Stream(stream) if !stream.dict.has(b"Length")),
            );
            (crate::pdf_source::object_value_count(object) + stream_length_extra) as isize
        };
        for id in expected_object_ids {
            let Some(new_obj) = new_objects.get(id) else {
                continue;
            };
            if object_exceeds_nesting_limit(new_obj, MAX_PDF_STRUCTURAL_NESTING) {
                return Err(domain_error(
                    NativeErrorCode::TooLarge,
                    format!(
                        "PDF object {} {} exceeds the {MAX_PDF_STRUCTURAL_NESTING}-level nesting ceiling",
                        id.0, id.1
                    ),
                ));
            }
            let new_values = reopened_value_count(new_obj);
            if (new_values as usize).saturating_sub(1) > crate::pdf_source::MAX_OBJECT_ELEMENTS {
                return Err(domain_error(
                    NativeErrorCode::TooLarge,
                    format!(
                        "PDF object {} {} exceeds the {}-element ceiling",
                        id.0,
                        id.1,
                        crate::pdf_source::MAX_OBJECT_ELEMENTS
                    ),
                ));
            }
            let old_values = match previous_objects.get(id) {
                Some(old_obj) => reopened_value_count(old_obj),
                None => {
                    new_object_numbers += 1;
                    0
                }
            };
            net_value_delta = net_value_delta.saturating_add(new_values - old_values);
        }
        budget.check_and_record_revision(
            expected_object_ids.len(),
            new_object_numbers,
            net_value_delta,
            wrote_xref_stream,
        )
    }

    /// Advances this append base in place from verified `revision_bytes`,
    /// resetting pending state when the revision is empty.
    pub(crate) fn advance_verified_revision_bytes(&mut self, revision_bytes: &[u8]) -> Result<()> {
        if revision_bytes.is_empty() {
            return self.reset_pending_revision();
        }
        let new_len = self
            .previous_len
            .checked_add(u64::try_from(revision_bytes.len())?)
            .ok_or("Incremental output size overflow")?;
        let new_last_byte = revision_bytes.last().copied();
        let new_xref_start = parse_number_after_last_marker(revision_bytes, b"startxref")
            .ok_or("Appended incremental revision is missing startxref")?;
        let was_xref_stream = matches!(
            self.get_prev_documents()
                .reference_table
                .cross_reference_type,
            lopdf::xref::XrefType::CrossReferenceStream
        );
        let wrote_xref_stream = was_xref_stream || new_xref_start > MAX_CLASSIC_XREF_OFFSET;
        self.advance_verified_revision(new_len, new_last_byte, new_xref_start, wrote_xref_stream)
    }

    pub(crate) fn get_prev_documents(&self) -> &Document {
        &self.previous_document
    }

    pub(crate) fn previous_xref_start(&self) -> u64 {
        self.previous_xref_start
    }

    pub(crate) fn previous_len(&self) -> u64 {
        self.previous_len
    }

    pub(crate) fn previous_last_byte(&self) -> Option<u8> {
        self.previous_last_byte
    }

    /// Read-only consumers decode a transient stream instead of retaining it.
    pub(crate) fn read_base_stream_bounded(
        &self,
        structural: Option<StructuralSource<'_>>,
        object_id: ObjectId,
        max_bytes: usize,
    ) -> Result<Option<Vec<u8>>> {
        let Ok(Object::Stream(stream)) = self.previous_document.get_object(object_id) else {
            return Ok(None);
        };
        if self.unavailable_base_streams.contains(&object_id) {
            if let Some(source) = structural {
                let mut transient = stream.clone();
                transient.set_content(source.raw_stream(object_id, max_bytes)?);
                return Ok(self.decoded_base_stream(&transient, max_bytes));
            }
        }
        Ok(self.decoded_base_stream(stream, max_bytes))
    }

    /// The decoded bytes of `stream`, whose `/Filter` may be an indirect object.
    /// `None` when they cannot be decoded: never its still encoded bytes.
    fn decoded_base_stream(&self, stream: &Stream, max_bytes: usize) -> Option<Vec<u8>> {
        let filtered = stream.dict.get(b"Filter").is_ok_and(|filter| {
            !filter.is_null() && !matches!(filter, Object::Array(items) if items.is_empty())
        });
        if filtered {
            decompressed_stream_with_limit_in_document(&self.previous_document, stream, max_bytes)
        } else {
            plain_stream_with_limit(stream, max_bytes)
        }
        .ok()
    }

    pub(crate) fn materialize_base_stream(
        &mut self,
        source: StructuralSource<'_>,
        object_id: ObjectId,
        max_bytes: usize,
    ) -> Result<()> {
        if !self.unavailable_base_streams.contains(&object_id) {
            return Ok(());
        }
        let bytes = source.raw_stream(object_id, max_bytes)?;
        self.set_base_stream_bytes(object_id, bytes)
    }

    pub(crate) fn opt_clone_object_to_new_document(&mut self, object_id: ObjectId) -> Result<()> {
        if self.new_document.has_object(object_id) {
            return Ok(());
        }
        if self.unavailable_base_streams.contains(&object_id) {
            return Err(format!(
                "Cannot rewrite unavailable base stream object {} {}",
                object_id.0, object_id.1
            )
            .into());
        }
        let old_object = self.previous_document.get_object(object_id)?;
        self.new_document.set_object(object_id, old_object.clone());
        Ok(())
    }
}

/// Returns true if any direct value inside `object` sits deeper than
/// `max_depth`, matching `pdf_source.rs`'s structural parser depth limit.
fn object_exceeds_nesting_limit(object: &Object, max_depth: usize) -> bool {
    let mut stack = vec![(object, 0usize)];
    while let Some((current, depth)) = stack.pop() {
        if depth > max_depth {
            return true;
        }
        match current {
            Object::Array(items) => {
                for item in items {
                    stack.push((item, depth + 1));
                }
            }
            Object::Dictionary(dictionary) => {
                for (_, value) in dictionary.iter() {
                    stack.push((value, depth + 1));
                }
            }
            Object::Stream(stream) => {
                for (_, value) in stream.dict.iter() {
                    stack.push((value, depth + 1));
                }
            }
            _ => {}
        }
    }
    false
}

/// The structural reader stands each base stream in as its dictionary with no
/// bytes at position 0; an eager load always records the stream's real file
/// offset. Such a stand-in's bytes are unknown, unless its declared /Length
/// says there are none.
/// What a fresh reader sees after an incremental append: the objects the
/// appended revision rewrote, over the base revision that is still in memory.
/// An `IncrementalDocument` is this view of itself; this form pairs two
/// documents that are not held in one.
pub(crate) struct AppendedRevision<'a> {
    base: &'a Document,
    appended: &'a Document,
}

impl<'a> AppendedRevision<'a> {
    pub(crate) fn from_documents(base: &'a Document, appended: &'a Document) -> Self {
        Self { base, appended }
    }
}

fn overlay_object<'a>(
    base: &'a Document,
    appended: &'a Document,
    object_id: ObjectId,
) -> Option<&'a Object> {
    appended
        .objects
        .get(&object_id)
        .or_else(|| base.objects.get(&object_id))
}

/// Appends rewrite page dictionaries, the catalog and annotation objects but
/// never restructure the page tree, so page identity comes from the base
/// revision. A mutation that adds or removes pages would have to walk the
/// appended tree instead. A page-local base holds only the pages it located,
/// by number.
fn overlay_page_ids(base: &Document, located: Option<&LocatedPages>) -> BTreeMap<u32, ObjectId> {
    match located {
        Some(located) => located
            .ids
            .iter()
            .map(|(index, page_id)| (index + 1, *page_id))
            .collect(),
        None => crate::pdf_source::collect_document_pages(base),
    }
}

impl PdfObjectSource for AppendedRevision<'_> {
    fn header_version(&self) -> Option<&str> {
        Some(self.base.version.as_str())
    }

    fn stored_object(&self, object_id: ObjectId) -> Option<&Object> {
        overlay_object(self.base, self.appended, object_id)
    }

    fn page_ids(&self) -> BTreeMap<u32, ObjectId> {
        overlay_page_ids(self.base, None)
    }

    fn root_id(&self) -> Result<ObjectId> {
        Ok(self.appended.trailer.get(b"Root")?.as_reference()?)
    }
}

impl PdfObjectSource for IncrementalDocument {
    fn located_pages(&self) -> Option<&LocatedPages> {
        self.located_pages.as_ref()
    }

    fn header_version(&self) -> Option<&str> {
        Some(self.previous_document.version.as_str())
    }

    fn real_spelling(&self, id: ObjectId, path: &[u8], value: f32) -> Option<&str> {
        IncrementalDocument::real_spelling(self, id, path, value)
    }

    fn has_real_spellings(&self) -> bool {
        self.has_base_reals || !self.pending_reals.is_empty()
    }

    fn stored_object(&self, object_id: ObjectId) -> Option<&Object> {
        overlay_object(&self.previous_document, &self.new_document, object_id)
    }

    fn page_ids(&self) -> BTreeMap<u32, ObjectId> {
        overlay_page_ids(&self.previous_document, self.located_pages.as_ref())
    }

    fn root_id(&self) -> Result<ObjectId> {
        Ok(self.new_document.trailer.get(b"Root")?.as_reference()?)
    }
}

impl PdfObjectStore for IncrementalDocument {
    fn object_mut(&mut self, object_id: ObjectId) -> Result<&mut Object> {
        self.opt_clone_object_to_new_document(object_id)?;
        Ok(self.new_document.get_object_mut(object_id)?)
    }

    fn delete_object(&mut self, object_id: ObjectId) {
        self.record_real_spellings(object_id, &[], Vec::new());
        self.new_document.set_object(object_id, Object::Null);
    }

    fn stored_objects(&self) -> impl Iterator<Item = (ObjectId, &Object)> {
        let appended = &self.new_document.objects;
        appended.iter().map(|(id, object)| (*id, object)).chain(
            self.previous_document
                .objects
                .iter()
                .filter(|(id, _)| !appended.contains_key(id))
                .map(|(id, object)| (*id, object)),
        )
    }

    fn max_id(&self) -> u32 {
        self.new_document.max_id
    }

    fn new_object_id(&mut self) -> ObjectId {
        self.new_document.new_object_id()
    }

    fn put_object(&mut self, object_id: ObjectId, object: Object) {
        self.record_real_spellings(object_id, &[], Vec::new());
        self.new_document.put_object(object_id, object);
    }

    fn set_real_spellings(&mut self, id: ObjectId, prefix: &[u8], entries: Vec<RealSpellingEntry>) {
        self.record_real_spellings(id, prefix, entries);
    }
}

#[cfg(test)]
fn read_last_byte(path: &Path, len: u64) -> Result<Option<u8>> {
    let mut file = File::open(path).map_err(io_domain_error)?;
    read_last_byte_from_file(&mut file, len)
}

#[cfg(test)]
pub(crate) fn read_last_byte_from_file(file: &mut File, len: u64) -> Result<Option<u8>> {
    if len == 0 {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(len - 1))?;
    let mut byte = [0_u8; 1];
    file.read_exact(&mut byte)?;
    Ok(Some(byte[0]))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(test)]
    pub(crate) use crate::types::RawStreamSource;

    #[test]
    fn indexed_base_reads_indirect_inherited_rotate_values() {
        let mut source = Document::with_version("1.7");
        let catalog_id = source.add_object(dictionary! {
            "Type" => "Catalog",
        });
        let pages_id = source.add_object(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference((3, 0))],
            "Count" => 1,
            "Rotate" => Object::Reference((4, 0)),
        });
        let page_id = source.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
        });
        source.add_object(Object::Integer(270));
        source
            .get_dictionary_mut(catalog_id)
            .unwrap()
            .set("Pages", Object::Reference(pages_id));
        source.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        source.save_to(&mut bytes).unwrap();

        let mut incremental = SourcePdf::open_append_base(&bytes[..], bytes.len() as u64)
            .and_then(|mut source| source.take_append_base())
            .unwrap();
        assert_eq!(
            resolve_page_rotation(incremental.get_prev_documents(), page_id).unwrap(),
            270
        );

        rotate_pages(
            &mut incremental,
            &[PageRotationMutation {
                page_index: 0,
                angle: 90,
            }],
        )
        .unwrap();
        assert_eq!(
            incremental
                .new_document
                .get_dictionary(page_id)
                .unwrap()
                .get(b"Rotate")
                .unwrap()
                .as_i64()
                .unwrap(),
            0
        );
    }

    #[test]
    fn a_base_stream_with_an_indirect_filter_is_decoded_or_unreadable() {
        struct InFile(Vec<u8>);
        impl RawStreamSource for InFile {
            fn raw_stream(&self, _: ObjectId, _: usize) -> Result<Vec<u8>> {
                Ok(self.0.clone())
            }
        }
        let plain = b"BT /F1 12 Tf (words) Tj ET ".repeat(20);
        let mut packed = Stream::new(dictionary! {}, plain.clone());
        packed.compress().unwrap();
        let packed = packed.content;
        assert_ne!(packed, plain);

        let mut document = Document::with_version("1.4");
        let name = document.add_object(Object::Name(b"FlateDecode".to_vec()));
        let missing = Object::Reference((99, 0));
        let filters = [
            (Object::Reference(name), Some(plain.clone())),
            (
                Object::Array(vec![Object::Reference(name)]),
                Some(plain.clone()),
            ),
            (Object::Name(b"FlateDecode".to_vec()), Some(plain)),
            (Object::Array(Vec::new()), Some(packed.clone())),
            (missing, None),
        ];
        for (filter, expected) in filters {
            let mut document = document.clone();
            let stream = Stream::new(dictionary! {"Filter" => filter.clone()}, packed.clone());
            let id = document.add_object(stream);
            let mut incremental = IncrementalDocument::from_document(document, 0, None);
            let read = |incremental: &IncrementalDocument| {
                let source = InFile(packed.clone());
                incremental
                    .read_base_stream_bounded(Some(&source), id, 4096)
                    .unwrap()
            };
            assert_eq!(read(&incremental), expected, "held, {filter:?}");
            incremental.unavailable_base_streams.insert(id);
            assert_eq!(read(&incremental), expected, "in the file, {filter:?}");
        }
    }

    #[test]
    fn materialized_stream_updates_declared_length_before_clone_and_save() {
        struct Recovered;
        impl RawStreamSource for Recovered {
            fn raw_stream(&self, _: ObjectId, _: usize) -> Result<Vec<u8>> {
                Ok(b"recovered bytes".to_vec())
            }
        }
        let mut document = Document::with_version("1.4");
        let root = document.add_object(dictionary! {"Type" => "Catalog"});
        document.trailer.set("Root", root);
        let stream_id = document.add_object(Stream::with_position(
            dictionary! {"Length" => 0, "Filter" => "DCTDecode"},
            0,
        ));
        let mut incremental = IncrementalDocument::from_document(document, 0, None);
        incremental.unavailable_base_streams.insert(stream_id);
        incremental
            .materialize_base_stream(&Recovered, stream_id, 1024)
            .unwrap();
        incremental
            .opt_clone_object_to_new_document(stream_id)
            .unwrap();
        let stream = incremental
            .new_document
            .get_object(stream_id)
            .unwrap()
            .as_stream()
            .unwrap();
        assert_eq!(stream.content, b"recovered bytes");
        assert_eq!(stream.dict.get(b"Length").unwrap().as_i64().unwrap(), 15);
        assert_eq!(
            stream.dict.get(b"Filter").unwrap().as_name().unwrap(),
            b"DCTDecode"
        );
        let mut bytes = Vec::new();
        incremental.previous_document.save_to(&mut bytes).unwrap();
        let reparsed = Document::load_mem(&bytes).unwrap();
        assert_eq!(
            reparsed
                .get_object(stream_id)
                .unwrap()
                .as_stream()
                .unwrap()
                .content,
            b"recovered bytes"
        );
    }

    #[test]
    fn advance_verified_revision_bytes_resets_empty_revision_without_changing_anchor() {
        let mut document = Document::with_version("1.5");
        let pages_id = document.new_object_id();
        let page_id = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        });
        document.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        document.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();

        let mut source = SourcePdf::open_append_base(bytes.as_slice(), bytes.len() as u64).unwrap();
        let mut incremental = source.take_append_base().unwrap();
        let initial_len = incremental.previous_len();
        let initial_xref = incremental.previous_xref_start();
        let initial_max_id = incremental.previous_document.max_id;

        // Add a non-emitted object, then advance with empty revision bytes.
        let scratch_id = incremental.new_document.add_object(dictionary! {
            "Type" => "ObjStm",
        });
        assert!(incremental.new_document.has_object(scratch_id));
        incremental.advance_verified_revision_bytes(&[]).unwrap();

        assert_eq!(incremental.previous_len(), initial_len);
        assert_eq!(incremental.previous_xref_start(), initial_xref);
        assert_eq!(incremental.previous_document.max_id, initial_max_id);
        assert!(!incremental.new_document.has_object(scratch_id));
        assert_eq!(
            incremental
                .new_document
                .trailer
                .get(b"Prev")
                .unwrap()
                .as_i64()
                .unwrap(),
            initial_xref as i64
        );
    }

    #[test]
    fn check_xref_budget_rejects_emitted_objects_exceeding_structural_nesting_limit() {
        let mut document = Document::with_version("1.5");
        document.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
        let pages_id = document.new_object_id();
        let page_id = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        });
        document.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        document.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();

        let make_nested_dict = |levels: usize| {
            let mut value = Object::Integer(1);
            for _ in 0..levels {
                value = Object::Dictionary(dictionary! { "N" => value });
            }
            value
        };

        let make_nested_array = |levels: usize| {
            let mut value = Object::Integer(1);
            for _ in 0..levels {
                value = Object::Array(vec![value]);
            }
            value
        };

        let make_nested_stream = |levels: usize| {
            let inner = make_nested_dict(levels - 1);
            Object::Stream(Stream::new(dictionary! { "N" => inner }, b"x".to_vec()))
        };

        // Ordinary top-level array and stream pass, and exact MAX_PDF_STRUCTURAL_NESTING (256)
        // passes for dicts, arrays, and stream dictionaries.
        let mut source = SourcePdf::open_append_base(bytes.as_slice(), bytes.len() as u64).unwrap();
        let mut budget = source.xref_budget();
        let mut inc_ok = source.take_append_base().unwrap();
        let ok_ids = vec![
            inc_ok
                .new_document
                .add_object(Object::Array(vec![1.into(), 2.into()])),
            inc_ok.new_document.add_object(Object::Stream(Stream::new(
                dictionary! { "Length" => 1 },
                b"x".to_vec(),
            ))),
            inc_ok
                .new_document
                .add_object(make_nested_dict(MAX_PDF_STRUCTURAL_NESTING)),
            inc_ok
                .new_document
                .add_object(make_nested_array(MAX_PDF_STRUCTURAL_NESTING)),
            inc_ok
                .new_document
                .add_object(make_nested_stream(MAX_PDF_STRUCTURAL_NESTING)),
        ];
        let ok_rev = build_incremental_revision(&mut inc_ok).unwrap();
        inc_ok
            .check_xref_budget(&mut budget, &ok_rev, &ok_ids)
            .expect("shallow containers and depth == MAX_PDF_STRUCTURAL_NESTING must pass");

        // MAX_PDF_STRUCTURAL_NESTING + 1 (257) levels must be refused before publishing
        // for dicts, arrays, and stream dictionaries alike.
        for (label, too_deep_object) in [
            ("dict", make_nested_dict(MAX_PDF_STRUCTURAL_NESTING + 1)),
            ("array", make_nested_array(MAX_PDF_STRUCTURAL_NESTING + 1)),
            ("stream", make_nested_stream(MAX_PDF_STRUCTURAL_NESTING + 1)),
        ] {
            let mut source2 =
                SourcePdf::open_append_base(bytes.as_slice(), bytes.len() as u64).unwrap();
            let mut budget2 = source2.xref_budget();
            let mut inc_too_deep = source2.take_append_base().unwrap();
            let deep_id = inc_too_deep.new_document.add_object(too_deep_object);
            let deep_rev = build_incremental_revision(&mut inc_too_deep).unwrap();
            let err = inc_too_deep
                .check_xref_budget(&mut budget2, &deep_rev, &[deep_id])
                .expect_err(&format!(
                    "{label} depth > MAX_PDF_STRUCTURAL_NESTING must be refused"
                ));
            assert_eq!(
                err.downcast_ref::<NativeError>().map(|e| e.code),
                Some(NativeErrorCode::TooLarge)
            );
        }
    }

    #[test]
    fn check_xref_budget_enforces_entry_value_and_promotion_ceilings() {
        let make_base = |xref_type: lopdf::xref::XrefType| -> (Vec<u8>, ObjectId) {
            let mut document = Document::with_version("1.5");
            let pages_id = document.new_object_id();
            let page_id = document.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            });
            document.objects.insert(
                pages_id,
                Object::Dictionary(dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![page_id.into()],
                    "Count" => 1,
                }),
            );
            let catalog_id = document.add_object(dictionary! {
                "Type" => "Catalog",
                "Pages" => pages_id,
            });
            document.trailer.set("Root", catalog_id);
            document.reference_table.cross_reference_type = xref_type;
            let mut bytes = Vec::new();
            document.save_to(&mut bytes).unwrap();
            (bytes, page_id)
        };

        let (classic_bytes, page_id) = make_base(lopdf::xref::XrefType::CrossReferenceTable);
        let setup_rewrite_plus_new = |bytes: &[u8], stream_base: bool| {
            let mut source = SourcePdf::open_append_base(bytes, bytes.len() as u64).unwrap();
            let budget = source.xref_budget();
            let mut inc = source.take_append_base().unwrap();
            if stream_base {
                inc.previous_document.reference_table.cross_reference_type =
                    lopdf::xref::XrefType::CrossReferenceStream;
            }
            inc.opt_clone_object_to_new_document(page_id).unwrap();
            inc.new_document
                .get_dictionary_mut(page_id)
                .unwrap()
                .set("Rotate", 90);
            let fresh_id = inc.new_document.add_object(dictionary! { "EVB" => 1 });
            (inc, budget, vec![page_id, fresh_id])
        };

        // Entry budget one below ceiling, 1 rewritten + 1 new object:
        // classic at MAX_CLASSIC_XREF_OFFSET fits; promoted (+1) and stream-base fail.
        let (inc_classic, mut b_classic, ids_classic) =
            setup_rewrite_plus_new(&classic_bytes, false);
        b_classic.entries = MAX_PDF_OBJECTS - 1;
        let rev_at_cap = format!("startxref\n{MAX_CLASSIC_XREF_OFFSET}\n%%EOF");
        inc_classic
            .check_xref_budget(&mut b_classic, rev_at_cap.as_bytes(), &ids_classic)
            .expect("classic append with 1 new object must fit at MAX_PDF_OBJECTS - 1");
        assert_eq!(b_classic.entries, MAX_PDF_OBJECTS);

        let (inc_promoted, mut b_promoted, ids_promoted) =
            setup_rewrite_plus_new(&classic_bytes, false);
        b_promoted.entries = MAX_PDF_OBJECTS - 1;
        let rev_over_cap = format!("startxref\n{}\n%%EOF", MAX_CLASSIC_XREF_OFFSET + 1);
        assert!(
            inc_promoted
                .check_xref_budget(&mut b_promoted, rev_over_cap.as_bytes(), &ids_promoted)
                .is_err(),
            "promoted append needs an extra xref stream entry and must fail at MAX_PDF_OBJECTS - 1"
        );

        let (inc_stream, mut b_stream, ids_stream) = setup_rewrite_plus_new(&classic_bytes, true);
        b_stream.entries = MAX_PDF_OBJECTS - 1;
        assert!(
            inc_stream
                .check_xref_budget(&mut b_stream, b"startxref\n120\n%%EOF", &ids_stream)
                .is_err(),
            "already-stream base needs an xref stream entry even at small offsets"
        );

        // At ceiling: rewriting existing object fits; adding one fresh object fails before write callback,
        // leaving previous revision bytes unchanged.
        let mut source_ceil =
            SourcePdf::open_append_base(classic_bytes.as_slice(), classic_bytes.len() as u64)
                .unwrap();
        let mut b_rewrite = source_ceil.xref_budget();
        b_rewrite.entries = MAX_PDF_OBJECTS;
        let mut inc_ceil = source_ceil.take_append_base().unwrap();
        inc_ceil.opt_clone_object_to_new_document(page_id).unwrap();
        inc_ceil
            .new_document
            .get_dictionary_mut(page_id)
            .unwrap()
            .set("Rotate", 180);
        let rev_rewrite = build_incremental_revision(&mut inc_ceil).unwrap();
        inc_ceil
            .check_xref_budget(&mut b_rewrite, &rev_rewrite, &[page_id])
            .expect("rewriting an existing object adds zero xref entries");

        let fresh_id = inc_ceil
            .new_document
            .add_object(dictionary! { "Fresh" => 1 });
        let rev_fresh = build_incremental_revision(&mut inc_ceil).unwrap();
        let mut disk_bytes = classic_bytes.clone();
        let mut write_called = false;
        let pre_write_gate = inc_ceil
            .check_xref_budget(&mut b_rewrite, &rev_fresh, &[page_id, fresh_id])
            .map(|()| {
                write_called = true;
                disk_bytes.extend_from_slice(&rev_fresh);
            });
        assert!(pre_write_gate.is_err());
        assert!(
            !write_called,
            "write callback must not run after budget refusal"
        );
        assert_eq!(disk_bytes, classic_bytes);

        // Stream without /Length charges +1 reopened value for synthesized /Length, and rewriting
        // an existing object with equal value count adds net delta 0 (not new + old).
        let mut source_val =
            SourcePdf::open_append_base(classic_bytes.as_slice(), classic_bytes.len() as u64)
                .unwrap();
        let mut b_val = source_val.xref_budget();
        let mut inc_val = source_val.take_append_base().unwrap();
        let mut raw_stream = Stream::new(Dictionary::new(), b"hi".to_vec());
        raw_stream.dict.remove(b"Length");
        let stream_obj = Object::Stream(raw_stream);
        let stream_raw_values = crate::pdf_source::object_value_count(&stream_obj);
        let stream_id = inc_val.new_document.add_object(stream_obj);
        b_val.values = 20_000_000 - stream_raw_values;
        assert!(
            inc_val
                .check_xref_budget(&mut b_val, b"startxref\n120\n%%EOF", &[stream_id])
                .is_err(),
            "stream without /Length must charge 1 extra value for serialized /Length"
        );
        b_val.values = 20_000_000 - stream_raw_values - 1;
        inc_val
            .check_xref_budget(&mut b_val, b"startxref\n120\n%%EOF", &[stream_id])
            .expect("exact value budget including synthesized /Length must pass");

        // Equal-value rewrite at the value ceiling passes (net_value_delta == 0).
        let mut source_eq =
            SourcePdf::open_append_base(classic_bytes.as_slice(), classic_bytes.len() as u64)
                .unwrap();
        let mut b_eq = source_eq.xref_budget();
        let mut inc_eq = source_eq.take_append_base().unwrap();
        inc_eq.opt_clone_object_to_new_document(page_id).unwrap();
        b_eq.values = 20_000_000;
        inc_eq
            .check_xref_budget(&mut b_eq, b"startxref\n120\n%%EOF", &[page_id])
            .expect("rewriting an existing object with equal values has zero net value delta");
    }

    #[test]
    fn advance_verified_revision_bytes_switches_xref_type_only_above_ten_digit_cap() {
        let mut doc = Document::with_version("1.5");
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog" });
        doc.trailer.set("Root", catalog_id);
        doc.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;

        // At MAX_CLASSIC_XREF_OFFSET: stays classic, max_id not bumped for xref stream,
        // written object promoted, non-emitted ObjStm skipped.
        let mut inc_cap = IncrementalDocument::from_document(doc.clone(), 100, Some(b'\n'));
        let kept_id = inc_cap.new_document.add_object(dictionary! { "EVB" => 1 });
        let skipped_id = inc_cap
            .new_document
            .add_object(dictionary! { "Type" => "ObjStm" });
        let pre_max = inc_cap.new_document.max_id;
        let rev_cap = format!("startxref\n{MAX_CLASSIC_XREF_OFFSET}\n%%EOF");
        inc_cap
            .advance_verified_revision_bytes(rev_cap.as_bytes())
            .unwrap();
        assert!(matches!(
            inc_cap
                .previous_document
                .reference_table
                .cross_reference_type,
            lopdf::xref::XrefType::CrossReferenceTable
        ));
        assert_eq!(inc_cap.previous_document.max_id, pre_max);
        assert!(inc_cap.previous_document.objects.contains_key(&kept_id));
        assert!(!inc_cap.previous_document.objects.contains_key(&skipped_id));

        // One byte over MAX_CLASSIC_XREF_OFFSET: switches to CrossReferenceStream and reserves xref ID.
        let mut inc_over = IncrementalDocument::from_document(doc, 100, Some(b'\n'));
        let _ = inc_over.new_document.add_object(dictionary! { "EVB" => 1 });
        let over_pre_max = inc_over.new_document.max_id;
        let rev_over = format!("startxref\n{}\n%%EOF", MAX_CLASSIC_XREF_OFFSET + 1);
        inc_over
            .advance_verified_revision_bytes(rev_over.as_bytes())
            .unwrap();
        assert!(matches!(
            inc_over
                .previous_document
                .reference_table
                .cross_reference_type,
            lopdf::xref::XrefType::CrossReferenceStream
        ));
        assert_eq!(inc_over.previous_document.max_id, over_pre_max + 1);
    }

    #[test]
    fn document_with_spellings_preserves_shortest_f32_decimals_for_print_form_box() {
        let mut raw = b"%PDF-1.7\n".to_vec();
        let objects: &[(u32, &str)] = &[
            (1, "<< /Type /Catalog /Pages 2 0 R >>"),
            (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
            (
                3,
                "<< /Type /Page /Parent 2 0 R /MediaBox [0.1 0.2 100.3 100.4] /Resources << >> /Contents 4 0 R >>",
            ),
            (4, "<< /Length 0 >>\nstream\n\nendstream"),
        ];
        let mut offsets = [0usize; 5];
        for &(id, body) in objects {
            offsets[id as usize] = raw.len();
            raw.extend_from_slice(format!("{id} 0 obj\n{body}\nendobj\n").as_bytes());
        }
        let xref_offset = raw.len();
        raw.extend_from_slice(b"xref\n0 5\n0000000000 65535 f \n");
        for offset in offsets.iter().skip(1) {
            raw.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        raw.extend_from_slice(
            format!("trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n")
                .as_bytes(),
        );

        // Confirm SourcePdf stores no retained spelling entries for shortest-decimal reals.
        let source = SourcePdf::open_plaintext(raw.as_slice(), raw.len() as u64).unwrap();
        assert!(
            !source.reals().contains_key(&(3, 0)),
            "0.1/0.2/100.3/100.4 match shortest f32 decimals and must have no stored spelling entries"
        );

        // Direct DocumentWithSpellings check: Some(&empty) keeps shortest f64; None widens binary f32.
        let empty_reals = HashMap::new();
        let box_with_map = crate::page_geometry::resolve_inherited_box(
            &DocumentWithSpellings::new(&source.document, Some(&empty_reals)),
            (3, 0),
            b"MediaBox",
        )
        .unwrap();
        assert_eq!(box_with_map.x1, 0.1_f64);
        assert_eq!(box_with_map.y1, 0.2_f64);
        assert_eq!(box_with_map.x2, 100.3_f64);
        assert_eq!(box_with_map.y2, 100.4_f64);

        let box_without_map = crate::page_geometry::resolve_inherited_box(
            &DocumentWithSpellings::new(&source.document, None),
            (3, 0),
            b"MediaBox",
        )
        .unwrap();
        assert_eq!(box_without_map.x1, f64::from(0.1_f32));
        assert_ne!(box_without_map.x1, 0.1_f64);

        // End-to-end print composition emits shortest decimal /BBox and translation /Matrix numbers.
        let printed =
            print_layout_bytes(&raw, None, PrintViewMode::Facing, PrintOrientation::Auto).unwrap();
        assert!(
            find_bytes(&printed.data, b"/BBox[0.1 0.2 100.3 100.4]").is_some()
                || find_bytes(&printed.data, b"/BBox [0.1 0.2 100.3 100.4]").is_some(),
            "expected shortest decimal /BBox in composed print form"
        );
        assert!(
            find_bytes(&printed.data, b"/Matrix[1 0 0 1 -0.1 -0.2]").is_some()
                || find_bytes(&printed.data, b"/Matrix [1 0 0 1 -0.1 -0.2]").is_some(),
            "expected shortest decimal translation in composed print form /Matrix"
        );
    }

    #[test]
    fn incremental_document_tracks_real_spellings_located_pages_and_stored_objects() {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let page1_id = doc.add_object(dictionary! { "Type" => "Page", "Parent" => pages_id });
        let page3_id = doc.add_object(dictionary! { "Type" => "Page", "Parent" => pages_id });
        doc.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page1_id.into(), page3_id.into()],
                "Count" => 2,
            },
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);

        let mut inc = IncrementalDocument::from_document(doc, 100, Some(b'\n'));
        assert!(!PdfObjectSource::has_real_spellings(&inc));

        let bits = 1.5_f32.to_bits();
        inc.record_real_spellings(
            page1_id,
            b"MediaBox",
            vec![(b"MediaBox[0]".as_slice().into(), bits, "1.500".into())],
        );
        inc.record_real_spellings(
            page1_id,
            b"CropBox",
            vec![(b"CropBox[0]".as_slice().into(), bits, "1.50".into())],
        );
        assert!(PdfObjectSource::has_real_spellings(&inc));
        assert_eq!(
            inc.real_spelling(page1_id, b"MediaBox[0]", 1.5),
            Some("1.500")
        );
        assert_eq!(
            inc.real_spelling(page1_id, b"CropBox[0]", 1.5),
            Some("1.50")
        );

        // Replacing MediaBox spellings clears only MediaBox while keeping CropBox,
        // and does not duplicate cleared prefixes.
        inc.record_real_spellings(
            page1_id,
            b"MediaBox",
            vec![(b"MediaBox[0]".as_slice().into(), bits, "1.5000".into())],
        );
        assert_eq!(inc.cleared_real_prefixes[&page1_id].len(), 2);
        assert_eq!(
            inc.real_spelling(page1_id, b"MediaBox[0]", 1.5),
            Some("1.5000")
        );
        assert_eq!(
            inc.real_spelling(page1_id, b"CropBox[0]", 1.5),
            Some("1.50")
        );

        // Advance verified revision moves pending spellings into base_reals; clearing MediaBox
        // afterward removes base_reals for MediaBox while retaining CropBox.
        inc.opt_clone_object_to_new_document(page1_id).unwrap();
        inc.advance_verified_revision(200, Some(b'\n'), 150, false)
            .unwrap();
        assert_eq!(
            inc.real_spelling(page1_id, b"MediaBox[0]", 1.5),
            Some("1.5000")
        );
        assert_eq!(
            inc.real_spelling(page1_id, b"CropBox[0]", 1.5),
            Some("1.50")
        );
        inc.record_real_spellings(page1_id, b"MediaBox", Vec::new());
        inc.opt_clone_object_to_new_document(page1_id).unwrap();
        inc.advance_verified_revision(300, Some(b'\n'), 250, false)
            .unwrap();
        assert_eq!(inc.real_spelling(page1_id, b"MediaBox[0]", 1.5), None);
        assert_eq!(
            inc.real_spelling(page1_id, b"CropBox[0]", 1.5),
            Some("1.50")
        );

        // Located pages use 1-based numbers (index + 1).
        inc.located_pages = Some(LocatedPages {
            count: 3,
            ids: BTreeMap::from([(0, page1_id), (2, page3_id)]),
        });
        let located_map = PdfObjectSource::page_ids(&inc);
        assert_eq!(located_map.get(&1), Some(&page1_id));
        assert_eq!(located_map.get(&3), Some(&page3_id));
        assert_eq!(located_map.len(), 2);

        // stored_objects yields overwritten objects from new_document once plus untouched base objects.
        inc.put_object(page1_id, Object::Dictionary(dictionary! { "Updated" => 1 }));
        let stored: Vec<(ObjectId, &Object)> = PdfObjectStore::stored_objects(&inc).collect();
        let page1_entries: Vec<_> = stored.iter().filter(|(id, _)| *id == page1_id).collect();
        assert_eq!(page1_entries.len(), 1);
        assert!(page1_entries[0].1.as_dict().unwrap().has(b"Updated"));
        assert!(stored.iter().any(|(id, _)| *id == catalog_id));
    }
}
