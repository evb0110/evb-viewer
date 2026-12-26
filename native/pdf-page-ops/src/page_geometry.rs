use super::*;
pub(crate) use evb_pdf_reader::page_geometry::*;

#[cfg(test)]
pub(crate) fn write_page_geometry(
    input_path: &Path,
    page_number: u32,
    output: &mut impl Write,
) -> Result<()> {
    // A read appends nothing, so any terminal revision the index reads will
    // do; encryption is refused from the index, before any decryption.
    let (file, len) = open_source_file(input_path)?;
    let document = load_page_geometry_source(file, len)
        .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
    let geometry = get_page_geometry(&document, page_number)?;
    serde_json::to_writer(output, &geometry)?;
    Ok(())
}

fn apply_crop_to_source<S: ByteSource>(
    source: S,
    len: u64,
    pages: &[u32],
    expectation: CropRevisionExpectation,
    mutate: impl FnOnce(&mut IncrementalDocument) -> Result<()>,
    write: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<u32> {
    let (_, mut incremental, resolver) = SourcePdf::open_page_geometry_append_base(source, len)
        .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
    let page_count = resolver.page_count();
    mutate(&mut incremental)?;
    incremental.new_document.version = incremental.get_prev_documents().version.clone();
    let revision = appended_revision_bytes(&mut incremental)?;
    let expected_object_ids = collect_incremental_append_object_ids(&incremental);
    let written = write(&revision)?;
    validate_incremental_append_bytes(
        &written,
        len,
        incremental.previous_xref_start(),
        &expected_object_ids,
    )?;
    validate_crop_revision_postconditions(&incremental, pages, expectation)?;
    Ok(page_count)
}

pub(crate) fn crop_pages_to_source<S: ByteSource>(
    source: S,
    len: u64,
    pages: &[u32],
    margins: CropMargins,
    write: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<u32> {
    apply_crop_to_source(
        source,
        len,
        pages,
        CropRevisionExpectation::Margins(margins),
        |incremental| crop_pages_incremental(incremental, pages, margins),
        write,
    )
}

pub(crate) fn remove_crop_from_pages_to_source<S: ByteSource>(
    source: S,
    len: u64,
    pages: &[u32],
    write: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<u32> {
    apply_crop_to_source(
        source,
        len,
        pages,
        CropRevisionExpectation::RestoreMediaBox,
        |incremental| remove_crop_from_pages_incremental(incremental, pages),
        write,
    )
}

#[cfg(test)]
fn write_crop_path(
    input_path: &Path,
    output_path: &Path,
    pages: &[u32],
    expectation: CropRevisionExpectation,
    mutate: impl FnOnce(&mut IncrementalDocument) -> Result<()>,
) -> Result<()> {
    let (file, len) = open_source_file(input_path)?;
    let (_, mut incremental, _) = SourcePdf::open_page_geometry_append_base(file, len)
        .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
    mutate(&mut incremental)?;
    append_incremental_page_revision(
        input_path,
        output_path,
        &mut incremental,
        pages,
        expectation,
    )
}

#[cfg(test)]
pub(crate) fn write_crop_pages_path(
    input_path: &Path,
    output_path: &Path,
    pages: &[u32],
    margins: CropMargins,
) -> Result<()> {
    write_crop_path(
        input_path,
        output_path,
        pages,
        CropRevisionExpectation::Margins(margins),
        |doc| crop_pages_incremental(doc, pages, margins),
    )
}

#[derive(Clone, Copy)]
pub(crate) enum CropRevisionExpectation {
    Margins(CropMargins),
    RestoreMediaBox,
}

#[cfg(test)]
pub(crate) fn append_incremental_page_revision(
    input_path: &Path,
    output_path: &Path,
    incremental: &mut IncrementalDocument,
    pages: &[u32],
    expectation: CropRevisionExpectation,
) -> Result<()> {
    incremental.new_document.version = incremental.get_prev_documents().version.clone();
    with_staged_incremental_output(input_path, output_path, |staged_output_path| {
        assert_append_output_length(staged_output_path, incremental.previous_len())?;
        let revision_bytes = build_incremental_revision(incremental)?;
        let expected_object_ids = collect_incremental_append_object_ids(incremental);
        write_incremental_revision(
            staged_output_path,
            incremental,
            &revision_bytes,
            &expected_object_ids,
        )?;
        validate_crop_revision_postconditions(incremental, pages, expectation)
    })
}

pub(crate) fn validate_page_crop_box_postcondition(
    document: &impl PdfObjectSource,
    page_number: u32,
    page_id: ObjectId,
    expectation: CropRevisionExpectation,
) -> Result<()> {
    let expected_crop_box = match expectation {
        CropRevisionExpectation::Margins(margins) => margins.crop_box(document, page_id)?,
        CropRevisionExpectation::RestoreMediaBox => {
            resolve_inherited_box(document, page_id, b"MediaBox")?
        }
    };
    let actual_crop_box = resolve_inherited_box(document, page_id, b"CropBox")?;
    for (actual, expected) in [
        (actual_crop_box.x1, expected_crop_box.x1),
        (actual_crop_box.y1, expected_crop_box.y1),
        (actual_crop_box.x2, expected_crop_box.x2),
        (actual_crop_box.y2, expected_crop_box.y2),
    ] {
        let expected_value = if document.has_real_spellings() {
            expected
        } else {
            object_to_f64(&exact_box_number(expected)?.0)?
        };
        if actual != expected_value {
            return Err(format!("Crop postcondition failed for page {page_number}").into());
        }
    }
    Ok(())
}

fn validate_crop_revision_postconditions(
    incremental: &IncrementalDocument,
    pages: &[u32],
    expectation: CropRevisionExpectation,
) -> Result<()> {
    let revision = incremental;
    let page_resolver = PageTreeResolver::new(revision)?;

    for &page_number in pages {
        let page_id = page_resolver.page_id(revision, page_number)?;
        validate_page_crop_box_postcondition(revision, page_number, page_id, expectation)?;
    }

    Ok(())
}

pub(crate) fn rotate_pages(
    document: &mut impl PdfObjectStore,
    rotations: &[PageRotationMutation],
) -> Result<()> {
    let pages = PageLookup::new(document, document.located_pages())?;
    let mut targets = Vec::with_capacity(rotations.len());
    for rotation in rotations {
        let page_number = rotation
            .page_index
            .checked_add(1)
            .ok_or("Page rotation index is outside the supported range")?;
        let page_id = pages.page_id(document, page_number)?;
        let current = resolve_page_rotation(document, page_id)?;
        targets.push((
            page_id,
            normalize_page_rotation(current.saturating_add(rotation.angle)),
        ));
    }
    for (page_id, rotation) in targets {
        let needs_letter = matches!(
            media_box_uses_letter_fallback(document, page_id, None),
            Ok(true)
        );
        if needs_letter {
            clear_box_spellings(document, page_id, b"MediaBox");
        }
        let page = document.dictionary_mut(page_id)?;
        if needs_letter {
            page.set("MediaBox", us_letter_media_box_object());
        }
        page.set("Rotate", Object::Integer(rotation));
    }
    Ok(())
}

fn preflight_page_crop(
    document: &impl PdfObjectSource,
    page_number: u32,
    page_id: ObjectId,
    margins: CropMargins,
) -> Result<(ObjectId, PdfRect, bool)> {
    let needs_letter = media_box_uses_letter_fallback(document, page_id, None)
        .map_err(|error| format!("{error} {page_number}"))?;
    let crop_box = margins
        .crop_box(document, page_id)
        .map_err(|error| format!("{error} {page_number}"))?;
    Ok((page_id, crop_box, needs_letter))
}

fn restore_page_crop_ids(document: &mut impl PdfObjectStore, page_ids: &[ObjectId]) -> Result<()> {
    let preflighted = page_ids
        .iter()
        .map(|&page_id| {
            let (restored, needs_letter) = prepare_restored_crop_box(document, page_id)?;
            Ok((page_id, restored, needs_letter))
        })
        .collect::<Result<Vec<_>>>()?;
    for (page_id, restored, needs_letter) in preflighted {
        apply_restored_crop_box_on_store(document, page_id, restored, needs_letter)?;
    }
    Ok(())
}

/// Applies page crops to a full or incremental document, preflighting every
/// selected page before mutating any page dictionary.
pub(crate) fn apply_page_crops(
    document: &mut impl PdfObjectStore,
    crops: &[PageCropMutation],
) -> Result<()> {
    for crop in crops {
        validate_crop_margins(crop.margins())?;
    }
    let pages = PageLookup::new(document, document.located_pages())?;
    let preflighted = crops
        .iter()
        .map(|crop| {
            let page_number = crop
                .page_index
                .checked_add(1)
                .ok_or("Page crop index is outside the supported range")?;
            let page_id = pages.page_id(document, page_number)?;
            preflight_page_crop(document, page_number, page_id, crop.margins())
        })
        .collect::<Result<Vec<_>>>()?;
    for (page_id, crop_box, needs_letter) in preflighted {
        set_page_crop_box_on_store(document, page_id, crop_box, needs_letter)?;
    }
    Ok(())
}

/// Restores `/CropBox` to each selected page's effective `/MediaBox`,
/// preflighting every selected page before mutating any page dictionary.
pub(crate) fn apply_page_crop_removals(
    document: &mut impl PdfObjectStore,
    page_indices: &[u32],
) -> Result<()> {
    let pages = PageLookup::new(document, document.located_pages())?;
    let page_ids = page_indices
        .iter()
        .map(|&page_index| {
            let page_number = page_index
                .checked_add(1)
                .ok_or("Page crop removal index is outside the supported range")?;
            pages.page_id(document, page_number)
        })
        .collect::<Result<Vec<_>>>()?;
    restore_page_crop_ids(document, &page_ids)
}

pub(crate) fn crop_pages_incremental(
    incremental: &mut IncrementalDocument,
    pages: &[u32],
    margins: CropMargins,
) -> Result<()> {
    validate_crop_margins(margins)?;
    let selected_pages = resolve_selected_page_ids(&*incremental, pages)?;
    let preflighted = selected_pages
        .into_iter()
        .map(|(page_number, page_id)| {
            preflight_page_crop(&*incremental, page_number, page_id, margins)
        })
        .collect::<Result<Vec<_>>>()?;
    for (page_id, crop_box, needs_letter) in preflighted {
        set_page_crop_box_on_store(incremental, page_id, crop_box, needs_letter)?;
    }
    Ok(())
}

pub(crate) fn validate_crop_margins(margins: CropMargins) -> Result<()> {
    for (label, value) in [
        ("top", margins.top),
        ("bottom", margins.bottom),
        ("left", margins.left),
        ("right", margins.right),
    ] {
        if !value.is_finite() || value < 0.0 {
            return Err(format!("Invalid {label} crop margin").into());
        }
    }
    Ok(())
}

pub(crate) fn remove_crop_from_pages_incremental(
    incremental: &mut IncrementalDocument,
    pages: &[u32],
) -> Result<()> {
    let page_ids: Vec<_> = resolve_selected_page_ids(&*incremental, pages)?
        .into_iter()
        .map(|(_, page_id)| page_id)
        .collect();
    restore_page_crop_ids(incremental, &page_ids)
}

fn resolve_selected_page_ids(
    document: &impl PdfObjectSource,
    pages: &[u32],
) -> Result<Vec<(u32, ObjectId)>> {
    let mut selected = Vec::new();
    selected
        .try_reserve_exact(pages.len())
        .map_err(|_| "Too many pages selected for crop")?;
    if pages.is_empty() {
        return Ok(selected);
    }

    let page_resolver = PageTreeResolver::new(document)?;
    for &page_number in pages {
        let page_id = page_resolver.page_id(document, page_number)?;
        selected.push((page_number, page_id));
    }
    Ok(selected)
}

fn clear_box_spellings(document: &mut impl PdfObjectStore, page_id: ObjectId, key: &[u8]) {
    let mut prefix = Vec::new();
    path_key(&mut prefix, key);
    document.set_real_spellings(page_id, &prefix, Vec::new());
}

pub(crate) fn set_page_crop_box_on_store(
    document: &mut impl PdfObjectStore,
    page_id: ObjectId,
    rect: PdfRect,
    needs_letter: bool,
) -> Result<()> {
    let crop = exact_box_object_and_spellings(b"CropBox", rect)?;
    apply_restored_crop_box_on_store(document, page_id, crop, needs_letter)
}

fn prepare_restored_crop_box(
    document: &impl PdfObjectSource,
    page_id: ObjectId,
) -> Result<((Object, Vec<RealSpellingEntry>), bool)> {
    if media_box_uses_letter_fallback(document, page_id, None)? {
        return Ok(((us_letter_media_box_object(), Vec::new()), true));
    }
    let _ = resolve_inherited_box(document, page_id, b"MediaBox")?;
    let owner = inherited_owner(document, page_id, b"MediaBox", None)?
        .ok_or("Missing inherited MediaBox")?;
    let media_object = document.dictionary(owner)?.get(b"MediaBox")?.clone();
    let mut spellings = Vec::new();
    if let Object::Array(items) = &media_object {
        let (mut src_prefix, mut dst_prefix) = (Vec::new(), Vec::new());
        path_key(&mut src_prefix, b"MediaBox");
        path_key(&mut dst_prefix, b"CropBox");
        for (index, item) in items.iter().enumerate() {
            if let Object::Real(value) = item {
                let mut src_path = src_prefix.clone();
                path_index(&mut src_path, index);
                if let Some(text) = document.real_spelling(owner, &src_path, *value) {
                    let mut dst_path = dst_prefix.clone();
                    path_index(&mut dst_path, index);
                    spellings.push((dst_path.into_boxed_slice(), value.to_bits(), text.into()));
                }
            }
        }
    }
    Ok(((media_object, spellings), false))
}

fn apply_restored_crop_box_on_store(
    document: &mut impl PdfObjectStore,
    page_id: ObjectId,
    (object, spellings): (Object, Vec<RealSpellingEntry>),
    needs_letter: bool,
) -> Result<()> {
    let mut crop_prefix = Vec::new();
    path_key(&mut crop_prefix, b"CropBox");
    if needs_letter {
        clear_box_spellings(document, page_id, b"MediaBox");
    }
    document.set_real_spellings(page_id, &crop_prefix, spellings);
    let page = document.dictionary_mut(page_id)?;
    if needs_letter {
        page.set("MediaBox", us_letter_media_box_object());
    }
    page.set("CropBox", object);
    Ok(())
}

const INHERITED_DEREF_LIMIT: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AncestorResourceSource {
    /// Indirect `/Resources` dictionary object ID.
    Indirect(ObjectId),
    /// `/Pages` ancestor object ID carrying a direct `/Resources` dictionary.
    DirectOnNode(ObjectId),
}

impl AncestorResourceSource {
    pub(crate) fn dictionary(self, doc: &Document) -> Option<&Dictionary> {
        match self {
            Self::Indirect(id) => doc.get_dictionary(id).ok(),
            Self::DirectOnNode(node_id) => doc
                .get_dictionary(node_id)
                .ok()?
                .get(b"Resources")
                .ok()?
                .as_dict()
                .ok(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InheritedOwnerSlot {
    None,
    Owner(ObjectId),
    DerefLimitExceeded,
}

impl InheritedOwnerSlot {
    pub(crate) fn into_result(self, key: &[u8]) -> Result<Option<ObjectId>> {
        match self {
            Self::None => Ok(None),
            Self::Owner(id) => Ok(Some(id)),
            Self::DerefLimitExceeded => Err(format!(
                "PDF reference chain exceeded the dereference limit while resolving {}",
                String::from_utf8_lossy(key)
            )
            .into()),
        }
    }
}

/// Top-down inherited page-tree state for one `/Pages` or `/Page` node.
/// Mirrors `inherited_owner`, `resolve_poppler_page_rotation`, and
/// `collect_page_resources` in O(1) per node.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PageTreeInheritedState {
    pub(crate) media_box: InheritedOwnerSlot,
    pub(crate) crop_box: InheritedOwnerSlot,
    pub(crate) resources: InheritedOwnerSlot,
    pub(crate) rotate: InheritedOwnerSlot,
    poppler_rotate: Option<i32>,
    pub(crate) parent_matches_ancestors: bool,
}

fn slot_step(
    doc: &impl PdfObjectSource,
    node_id: ObjectId,
    dict: &Dictionary,
    key: &[u8],
    inherited: InheritedOwnerSlot,
) -> InheritedOwnerSlot {
    let Ok(mut value) = dict.get(key) else {
        return inherited;
    };
    for _ in 0..INHERITED_DEREF_LIMIT {
        match value {
            Object::Null => return inherited,
            Object::Reference(id) => match doc.stored_object(*id) {
                Some(target) => value = target,
                None => return inherited,
            },
            _ => return InheritedOwnerSlot::Owner(node_id),
        }
    }
    InheritedOwnerSlot::DerefLimitExceeded
}

fn poppler_rotate_step(
    doc: &impl PdfObjectSource,
    dict: Option<&Dictionary>,
    inherited: Option<i32>,
) -> Option<i32> {
    let mut effective = inherited?;
    let Ok(mut object) = dict?.get(b"Rotate") else {
        return Some(effective);
    };
    for _ in 0..INHERITED_DEREF_LIMIT {
        match object {
            Object::Reference(next_id) => object = doc.stored_object(*next_id)?,
            Object::Integer(v) => {
                if let Ok(int) = i32::try_from(*v) {
                    effective = int;
                }
                return Some(effective);
            }
            _ => return Some(effective),
        }
    }
    None
}

impl PageTreeInheritedState {
    const EMPTY: Self = Self {
        media_box: InheritedOwnerSlot::None,
        crop_box: InheritedOwnerSlot::None,
        resources: InheritedOwnerSlot::None,
        rotate: InheritedOwnerSlot::None,
        poppler_rotate: Some(0),
        parent_matches_ancestors: true,
    };

    pub(crate) fn root(doc: &impl PdfObjectSource, root_id: ObjectId) -> Self {
        Self::EMPTY.advance(doc, None, root_id, None)
    }

    pub(crate) fn advance(
        self,
        doc: &impl PdfObjectSource,
        parent_id: Option<ObjectId>,
        node_id: ObjectId,
        resources: Option<&mut Vec<AncestorResourceSource>>,
    ) -> Self {
        let dict = doc.dictionary(node_id).ok();
        let poppler_rotate = poppler_rotate_step(doc, dict, self.poppler_rotate);
        let Some(dict) = dict else {
            return Self {
                poppler_rotate,
                parent_matches_ancestors: false,
                ..self
            };
        };
        let parent_ref = dict.get(b"Parent").and_then(Object::as_reference).ok();
        let parent_matches_ancestors = self.parent_matches_ancestors && parent_ref == parent_id;
        if let Some(sources) = resources {
            match dict.get(b"Resources") {
                Ok(Object::Reference(res_id)) => {
                    sources.push(AncestorResourceSource::Indirect(*res_id));
                }
                Ok(Object::Dictionary(_)) => {
                    sources.push(AncestorResourceSource::DirectOnNode(node_id));
                }
                _ => {}
            }
        }
        Self {
            media_box: slot_step(doc, node_id, dict, b"MediaBox", self.media_box),
            crop_box: slot_step(doc, node_id, dict, b"CropBox", self.crop_box),
            resources: slot_step(doc, node_id, dict, b"Resources", self.resources),
            rotate: slot_step(doc, node_id, dict, b"Rotate", self.rotate),
            poppler_rotate,
            parent_matches_ancestors,
        }
    }

    pub(crate) fn slot(self, key: &[u8]) -> InheritedOwnerSlot {
        match key {
            b"MediaBox" => self.media_box,
            b"CropBox" => self.crop_box,
            b"Resources" => self.resources,
            b"Rotate" => self.rotate,
            _ => InheritedOwnerSlot::None,
        }
    }

    pub(crate) fn poppler_rotation(self) -> Option<i64> {
        self.poppler_rotate
            .map(|r| normalize_page_rotation(i64::from(r)))
    }

    pub(crate) fn inherited_owner_for(
        self,
        doc: &impl PdfObjectSource,
        page_id: ObjectId,
        key: &[u8],
        use_ancestors: bool,
    ) -> Result<Option<ObjectId>> {
        if use_ancestors || self.parent_matches_ancestors {
            self.slot(key).into_result(key)
        } else {
            inherited_owner(doc, page_id, key, None)
        }
    }
}

/// Incrementally maintains top-down inherited state along `/Kids` ancestor prefixes
/// so each `/Pages` node is inspected once instead of O(pages * depth).
#[derive(Default)]
pub(crate) struct PageTreeInheritanceStack {
    frames: Vec<(ObjectId, PageTreeInheritedState, usize)>,
    ancestor_resources: Vec<AncestorResourceSource>,
}

impl PageTreeInheritanceStack {
    pub(crate) fn page_state(
        &mut self,
        doc: &impl PdfObjectSource,
        page_id: ObjectId,
        ancestors: &[ObjectId],
    ) -> PageTreeInheritedState {
        if self.frames.len() != ancestors.len()
            || self.frames.last().map(|f| f.0) != ancestors.last().copied()
        {
            let common = self
                .frames
                .iter()
                .zip(ancestors)
                .take_while(|(f, &id)| f.0 == id)
                .count();
            if common < self.frames.len() {
                let res_len = common.checked_sub(1).map_or(0, |i| self.frames[i].2);
                self.frames.truncate(common);
                self.ancestor_resources.truncate(res_len);
            }
            for &node_id in &ancestors[common..] {
                let (parent_id, base) = self
                    .frames
                    .last()
                    .map_or((None, PageTreeInheritedState::EMPTY), |f| (Some(f.0), f.1));
                let state =
                    base.advance(doc, parent_id, node_id, Some(&mut self.ancestor_resources));
                self.frames
                    .push((node_id, state, self.ancestor_resources.len()));
            }
        }
        match self.frames.last() {
            Some(&(parent_id, state, _)) => state.advance(doc, Some(parent_id), page_id, None),
            None => PageTreeInheritedState::root(doc, page_id),
        }
    }

    pub(crate) fn ancestor_resources(&self) -> &[AncestorResourceSource] {
        &self.ancestor_resources
    }
}

/// Caches parsed boxes, rotations, and `/MediaBox` fallback checks per
/// inheriting `/Pages` ancestor ID (`owner != page_id`), bounded to
/// `MAX_CACHED_ANCESTORS` entries per table for each operation.
const MAX_CACHED_ANCESTORS: usize = 512;

#[derive(Default)]
pub(crate) struct PageGeometryCache {
    media_boxes: HashMap<ObjectId, PdfRect>,
    crop_boxes: HashMap<ObjectId, Option<PdfRect>>,
    rotations: HashMap<ObjectId, i64>,
    letter_fallbacks: HashMap<ObjectId, bool>,
}

fn insert_bounded<V>(map: &mut HashMap<ObjectId, V>, key: ObjectId, value: V) {
    if map.len() >= MAX_CACHED_ANCESTORS {
        map.clear();
    }
    map.insert(key, value);
}

impl PageGeometryCache {
    pub(crate) fn resolve_page_boxes(
        &mut self,
        doc: &impl PdfObjectSource,
        page_id: ObjectId,
        state: PageTreeInheritedState,
    ) -> Result<(PdfRect, Option<PdfRect>, PdfRect)> {
        if !state.parent_matches_ancestors {
            let media_box = resolve_inherited_box(doc, page_id, b"MediaBox")?;
            let crop_box = resolve_inherited_box(doc, page_id, b"CropBox")
                .ok()
                .and_then(|crop| intersect_rect(crop, media_box));
            return Ok((media_box, crop_box, crop_box.unwrap_or(media_box)));
        }
        let media_box = match state.media_box.into_result(b"MediaBox")? {
            None => US_LETTER_MEDIA_BOX,
            Some(owner) if owner == page_id => resolve_inherited_box(doc, owner, b"MediaBox")?,
            Some(owner) => match self.media_boxes.get(&owner).copied() {
                Some(rect) => rect,
                None => {
                    let rect = resolve_inherited_box(doc, owner, b"MediaBox")?;
                    insert_bounded(&mut self.media_boxes, owner, rect);
                    rect
                }
            },
        };
        let raw_crop = match state.crop_box {
            InheritedOwnerSlot::None | InheritedOwnerSlot::DerefLimitExceeded => None,
            InheritedOwnerSlot::Owner(owner) if owner == page_id => {
                resolve_inherited_box(doc, owner, b"CropBox").ok()
            }
            InheritedOwnerSlot::Owner(owner) => match self.crop_boxes.get(&owner).copied() {
                Some(rect) => rect,
                None => {
                    let rect = resolve_inherited_box(doc, owner, b"CropBox").ok();
                    insert_bounded(&mut self.crop_boxes, owner, rect);
                    rect
                }
            },
        };
        let crop_box = raw_crop.and_then(|crop| intersect_rect(crop, media_box));
        Ok((media_box, crop_box, crop_box.unwrap_or(media_box)))
    }

    pub(crate) fn resolve_rotation(
        &mut self,
        doc: &impl PdfObjectSource,
        page_id: ObjectId,
        state: PageTreeInheritedState,
        use_ancestors: bool,
    ) -> Result<i64> {
        if !use_ancestors && !state.parent_matches_ancestors {
            return resolve_page_rotation_with_ancestors(doc, page_id, None);
        }
        match state.rotate.into_result(b"Rotate")? {
            None => Ok(0),
            Some(owner) if owner == page_id => {
                resolve_page_rotation_with_ancestors(doc, owner, Some(&[]))
            }
            Some(owner) => match self.rotations.get(&owner).copied() {
                Some(rotation) => Ok(rotation),
                None => {
                    let rotation = resolve_page_rotation_with_ancestors(doc, owner, Some(&[]))?;
                    insert_bounded(&mut self.rotations, owner, rotation);
                    Ok(rotation)
                }
            },
        }
    }

    fn media_box_uses_letter_fallback(
        &mut self,
        doc: &impl PdfObjectSource,
        owner: ObjectId,
        cacheable: bool,
    ) -> Result<bool> {
        if cacheable {
            if let Some(&cached) = self.letter_fallbacks.get(&owner) {
                return Ok(cached);
            }
        }
        let fallback = media_box_uses_letter_fallback(doc, owner, Some(&[]))?;
        if cacheable {
            insert_bounded(&mut self.letter_fallbacks, owner, fallback);
        }
        Ok(fallback)
    }
}

/// Precomputed per-page inherited owners from a single top-down page-tree walk.
pub(crate) struct PageTreeInheritedMap {
    pages: HashMap<ObjectId, PageTreeInheritedState>,
}

impl PageTreeInheritedMap {
    pub(crate) fn build(doc: &impl PdfObjectSource) -> Result<Self> {
        let resolver = PageTreeResolver::new(doc)?;
        let mut stack = PageTreeInheritanceStack::default();
        let mut pages = HashMap::with_capacity(resolver.page_count() as usize);
        resolver.for_each_page_id_with_ancestors_and_count(doc, |page_id, ancestors| {
            pages.insert(page_id, stack.page_state(doc, page_id, ancestors));
            Ok(())
        })?;
        Ok(Self { pages })
    }

    pub(crate) fn inherited_owner(
        &self,
        doc: &impl PdfObjectSource,
        page_id: ObjectId,
        key: &[u8],
    ) -> Result<Option<ObjectId>> {
        if let Some(&state) = self
            .pages
            .get(&page_id)
            .filter(|s| s.parent_matches_ancestors)
        {
            return state.slot(key).into_result(key);
        }
        inherited_owner(doc, page_id, key, None)
    }

    pub(crate) fn materialize_page_properties(
        &self,
        doc: &impl PdfObjectSource,
        page_id: ObjectId,
        page: &mut Dictionary,
        cache: &mut PageGeometryCache,
    ) -> Result<()> {
        let Some(&state) = self
            .pages
            .get(&page_id)
            .filter(|s| s.parent_matches_ancestors)
        else {
            return materialize_inherited_page_properties(doc, page_id, page, None);
        };
        for key in INHERITABLE_PAGE_KEYS {
            let owner = state.slot(key).into_result(key)?;
            if key == b"MediaBox"
                && match owner {
                    None => true,
                    Some(id) => cache.media_box_uses_letter_fallback(doc, id, id != page_id)?,
                }
            {
                page.set("MediaBox", us_letter_media_box_object());
                continue;
            }
            match owner {
                Some(owner_id) if owner_id != page_id => {
                    page.set(key.to_vec(), doc.dictionary(owner_id)?.get(key)?.clone());
                }
                Some(_) => {}
                None => {
                    page.remove(key);
                    if key == b"Resources" {
                        page.set("Resources", Dictionary::new());
                    }
                }
            }
        }
        Ok(())
    }
}

/// Collects a page's `/Resources` dictionaries iteratively from nearest (the
/// page itself) to farthest (the root `/Pages` node) up to
/// [`PAGE_TREE_DEPTH_LIMIT`], preserving inheritance order across any mix of
/// direct and indirect `/Resources` dictionaries without `lopdf`'s 100-level
/// recursive nesting cap.
pub(crate) fn collect_page_resources(
    document: &Document,
    page_id: ObjectId,
) -> lopdf::Result<Vec<&Dictionary>> {
    let mut resources = Vec::new();
    let Ok(mut page_node) = document.get_dictionary(page_id) else {
        return Ok(resources);
    };
    let mut already_seen = HashSet::from([page_id]);
    loop {
        match page_node.get(b"Resources") {
            Ok(Object::Reference(resource_id)) => {
                if let Ok(dict) = document.get_dictionary(*resource_id) {
                    resources.push(dict);
                }
            }
            Ok(Object::Dictionary(dict)) => resources.push(dict),
            _ => {}
        }
        let Ok(parent_id) = page_node.get(b"Parent").and_then(Object::as_reference) else {
            break;
        };
        if !already_seen.insert(parent_id) {
            return Err(lopdf::Error::ReferenceCycle(parent_id));
        }
        if already_seen.len() > PAGE_TREE_DEPTH_LIMIT {
            return Err(lopdf::Error::RecursionLimit);
        }
        page_node = document.get_dictionary(parent_id)?;
    }
    Ok(resources)
}

#[cfg(test)]
mod resource_depth_tests {
    use super::*;

    fn deep_tree_document(depth: usize) -> (Document, ObjectId, ObjectId) {
        let mut doc = Document::with_version("1.7");
        let image_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 16,
                "Height" => 16,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            vec![128u8; 256],
        ));
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let resources_id = doc.add_object(dictionary! {
            "XObject" => dictionary! { "Im0" => image_id },
            "Font" => dictionary! { "F1" => font_id },
        });
        let content_id = doc.add_object(Stream::new(
            Dictionary::new(),
            b"q 612 0 0 792 0 0 cm /Im0 Do Q BT /F1 12 Tf 72 720 Td (Hi) Tj ET".to_vec(),
        ));

        let mut parent_id: Option<ObjectId> = None;
        let mut root_pages_id = (0, 0);
        for level in 0..depth {
            let node_id = doc.new_object_id();
            if level == 0 {
                root_pages_id = node_id;
            }
            let mut dict = dictionary! {
                "Type" => "Pages",
                "Count" => 1,
                "Kids" => Vec::<Object>::new(),
            };
            if level == 0 {
                dict.set("MediaBox", vec![0.into(), 0.into(), 612.into(), 792.into()]);
                dict.set("Resources", resources_id);
            }
            if let Some(pid) = parent_id {
                dict.set("Parent", pid);
                doc.get_dictionary_mut(pid)
                    .unwrap()
                    .set("Kids", vec![node_id.into()]);
            }
            doc.objects.insert(node_id, Object::Dictionary(dict));
            parent_id = Some(node_id);
        }
        let leaf_parent = parent_id.expect("depth >= 1");
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => leaf_parent,
            "Contents" => content_id,
        });
        doc.get_dictionary_mut(leaf_parent)
            .unwrap()
            .set("Kids", vec![page_id.into()]);
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => root_pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        (doc, page_id, resources_id)
    }

    #[test]
    fn collect_page_resources_handles_deep_trees_up_to_limit_and_cycles() {
        for depth in [1usize, 100, 101, 128, 200, 255] {
            let (doc, page_id, resources_id) = deep_tree_document(depth);
            let expected_dict = doc.get_dictionary(resources_id).unwrap();
            let resources = collect_page_resources(&doc, page_id)
                .unwrap_or_else(|err| panic!("depth {depth} should succeed: {err}"));
            assert_eq!(resources, vec![expected_dict], "depth {depth}");

            let sizes = crate::page_sizes::collect_page_sizes(&doc)
                .unwrap_or_else(|err| panic!("page sizes at depth {depth} failed: {err}"));
            assert_eq!(sizes.pages.len(), 1);
            let json = serde_json::to_value(&sizes.pages[0]).unwrap();
            assert_eq!(json["dominantImageWidthPx"], 16);
            assert_eq!(json["dominantImageHeightPx"], 16);

            let fonts = crate::text_layer::page_fonts(&doc, page_id)
                .unwrap_or_else(|err| panic!("page_fonts at depth {depth} failed: {err}"));
            assert!(fonts.contains_key(b"F1".as_slice()), "depth {depth}");

            let xobjects = crate::text_layer::page_xobjects(&doc, page_id)
                .unwrap_or_else(|err| panic!("page_xobjects at depth {depth} failed: {err}"))
                .expect("inherited XObject dict");
            assert!(xobjects.has(b"Im0"), "depth {depth}");
        }

        // Depth 256 and deeper exceed PAGE_TREE_DEPTH_LIMIT (256 nodes including the leaf)
        // and stay iterative even on a small 256 KiB stack.
        let handle = std::thread::Builder::new()
            .name("page-resources-small-stack".into())
            .stack_size(256 * 1024)
            .spawn(|| {
                let (at_limit, page_255, res_255) = deep_tree_document(255);
                let got = collect_page_resources(&at_limit, page_255).unwrap();
                assert_eq!(got, vec![at_limit.get_dictionary(res_255).unwrap()]);

                for depth in [256usize, 512] {
                    let (too_deep, page_id, _) = deep_tree_document(depth);
                    assert!(
                        matches!(
                            collect_page_resources(&too_deep, page_id),
                            Err(lopdf::Error::RecursionLimit)
                        ),
                        "depth {depth} must fail with RecursionLimit"
                    );
                }
            })
            .expect("spawn small-stack thread");
        handle.join().expect("small-stack check must not overflow");

        // Self-cycle on the page leaf is rejected immediately.
        let mut self_cycle = Document::with_version("1.7");
        let page_id = self_cycle.new_object_id();
        self_cycle.objects.insert(
            page_id,
            Object::Dictionary(dictionary! {
                "Type" => "Page",
                "Parent" => page_id,
            }),
        );
        assert!(matches!(
            collect_page_resources(&self_cycle, page_id),
            Err(lopdf::Error::ReferenceCycle(id)) if id == page_id
        ));

        // Ancestor cycle is rejected with the repeated ancestor ID.
        let mut parent_cycle = Document::with_version("1.7");
        let p1 = parent_cycle.new_object_id();
        let p2 = parent_cycle.new_object_id();
        parent_cycle.objects.insert(
            p1,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Parent" => p2,
            }),
        );
        parent_cycle.objects.insert(
            p2,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Parent" => p1,
            }),
        );
        let leaf = parent_cycle.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => p1,
        });
        assert!(matches!(
            collect_page_resources(&parent_cycle, leaf),
            Err(lopdf::Error::ReferenceCycle(id)) if id == p1
        ));
    }

    #[test]
    fn collect_page_resources_preserves_mixed_direct_and_indirect_inheritance_order() {
        let mut doc = Document::with_version("1.7");
        let image = |doc: &mut Document, side: i64| {
            doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => side,
                    "Height" => side,
                    "ColorSpace" => "DeviceGray",
                    "BitsPerComponent" => 8,
                },
                vec![128u8; (side * side) as usize],
            ))
        };
        let font = |doc: &mut Document, base: &str| {
            doc.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => base,
            })
        };

        let img_gp = image(&mut doc, 8);
        let img_parent = image(&mut doc, 32);
        let font_gp = font(&mut doc, "Courier");
        let font_parent = font(&mut doc, "Times-Roman");
        let font_page = font(&mut doc, "Helvetica");

        // Case A: Page indirect -> Parent direct -> Grandparent indirect.
        // Parent's direct /Resources must override Grandparent's indirect /Resources.
        let gp_res_id = doc.add_object(dictionary! {
            "XObject" => dictionary! { "Im0" => img_gp },
            "Font" => dictionary! { "FShared" => font_gp, "FGpOnly" => font_gp },
        });
        let page_res_id = doc.add_object(dictionary! {
            "Font" => dictionary! { "FPage" => font_page },
        });
        let content_id = doc.add_object(Stream::new(
            Dictionary::new(),
            b"q 612 0 0 792 0 0 cm /Im0 Do Q".to_vec(),
        ));

        let gp_id = doc.new_object_id();
        let parent_id = doc.new_object_id();
        let page_a = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => parent_id,
            "Resources" => page_res_id,
            "Contents" => content_id,
        });
        // Case B: sibling page sharing the same /Pages parent and inheriting
        // through two stacked direct /Resources dicts over an indirect root dict.
        let mid_b_id = doc.new_object_id();
        let page_b = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => mid_b_id,
            "Contents" => content_id,
        });
        doc.objects.insert(
            mid_b_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Parent" => parent_id,
                "Count" => 1,
                "Kids" => vec![page_b.into()],
                "Resources" => dictionary! {
                    "Font" => dictionary! { "FMid" => font_page },
                },
            }),
        );
        doc.objects.insert(
            parent_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Parent" => gp_id,
                "Count" => 2,
                "Kids" => vec![page_a.into(), mid_b_id.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "Im0" => img_parent },
                    "Font" => dictionary! { "FShared" => font_parent },
                },
            }),
        );
        doc.objects.insert(
            gp_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Count" => 2,
                "Kids" => vec![parent_id.into()],
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Resources" => gp_res_id,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => gp_id,
        });
        doc.trailer.set("Root", catalog_id);

        let resources_a = collect_page_resources(&doc, page_a).unwrap();
        assert_eq!(resources_a.len(), 3);
        let resources_b = collect_page_resources(&doc, page_b).unwrap();
        assert_eq!(resources_b.len(), 3);

        let sizes = crate::page_sizes::collect_page_sizes(&doc).unwrap();
        assert_eq!(sizes.pages.len(), 2);
        for page_entry in &sizes.pages {
            let json = serde_json::to_value(page_entry).unwrap();
            assert_eq!(json["dominantImageWidthPx"], 32);
            assert_eq!(json["dominantImageHeightPx"], 32);
        }

        let fonts_a = crate::text_layer::page_fonts(&doc, page_a).unwrap();
        assert_eq!(
            fonts_a.get(b"FShared".as_slice()),
            Some(&font_parent.into())
        );
        assert_eq!(fonts_a.get(b"FPage".as_slice()), Some(&font_page.into()));
        assert_eq!(fonts_a.get(b"FGpOnly".as_slice()), Some(&font_gp.into()));

        let xobjects_a = crate::text_layer::page_xobjects(&doc, page_a)
            .unwrap()
            .expect("parent direct XObject dict");
        assert_eq!(
            xobjects_a.get(b"Im0").unwrap(),
            &Object::Reference(img_parent)
        );

        let xobjects_b = crate::text_layer::page_xobjects(&doc, page_b)
            .unwrap()
            .expect("grandparent direct XObject dict");
        assert_eq!(
            xobjects_b.get(b"Im0").unwrap(),
            &Object::Reference(img_parent)
        );
    }

    #[test]
    fn collect_page_resources_allows_shared_resources_and_shared_pages_ancestors() {
        let mut doc = Document::with_version("1.7");
        let shared_res_id = doc.add_object(dictionary! {
            "Font" => dictionary! {
                "F1" => dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" }
            },
        });
        let root_id = doc.new_object_id();
        let mid_id = doc.new_object_id();
        let p1 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => mid_id,
            "Resources" => shared_res_id,
        });
        let p2 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => mid_id,
        });
        doc.objects.insert(
            mid_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Parent" => root_id,
                "Count" => 2,
                "Kids" => vec![p1.into(), p2.into()],
                "Resources" => shared_res_id,
            }),
        );
        doc.objects.insert(
            root_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Count" => 2,
                "Kids" => vec![mid_id.into()],
                "Resources" => shared_res_id,
            }),
        );
        let shared_dict = doc.get_dictionary(shared_res_id).unwrap();
        assert_eq!(
            collect_page_resources(&doc, p1).unwrap(),
            vec![shared_dict, shared_dict, shared_dict]
        );
        assert_eq!(
            collect_page_resources(&doc, p2).unwrap(),
            vec![shared_dict, shared_dict]
        );
    }

    #[test]
    fn collect_page_resources_matches_lopdf_across_repository_fixtures() {
        let mut checked_pages = 0usize;
        for path in crate::pdf_source::repository_fixture_pdfs() {
            let Ok(doc) = Document::load(&path) else {
                continue;
            };
            for page_id in doc.get_pages().into_values() {
                let expected = doc.get_page_resources(page_id).map(|(direct, ids)| {
                    direct
                        .into_iter()
                        .chain(ids.into_iter().filter_map(|id| doc.get_dictionary(id).ok()))
                        .collect::<Vec<_>>()
                });
                let actual = collect_page_resources(&doc, page_id);
                assert_eq!(
                    actual.as_ref().ok(),
                    expected.as_ref().ok(),
                    "resource mismatch on {} page {:?}",
                    path.display(),
                    page_id
                );
                assert_eq!(
                    actual.is_err(),
                    expected.is_err(),
                    "error mismatch on {} page {:?}",
                    path.display(),
                    page_id
                );
                checked_pages += 1;
            }
        }
        assert!(checked_pages > 0);
    }
}
