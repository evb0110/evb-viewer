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
/// `lopdf::Document::get_page_resources` in O(1) per node.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PageTreeInheritedState {
    pub(crate) media_box: InheritedOwnerSlot,
    pub(crate) crop_box: InheritedOwnerSlot,
    pub(crate) resources: InheritedOwnerSlot,
    pub(crate) rotate: InheritedOwnerSlot,
    poppler_rotate: Option<i32>,
    pub(crate) parent_matches_ancestors: bool,
    pub(crate) direct_resources_owner: Option<ObjectId>,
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
        direct_resources_owner: None,
    };

    pub(crate) fn root(doc: &impl PdfObjectSource, root_id: ObjectId) -> Self {
        Self::EMPTY.advance(doc, None, root_id, None)
    }

    pub(crate) fn advance(
        self,
        doc: &impl PdfObjectSource,
        parent_id: Option<ObjectId>,
        node_id: ObjectId,
        indirect_resources: Option<&mut Vec<ObjectId>>,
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
        let mut direct_resources_owner = self.direct_resources_owner;
        match dict.get(b"Resources") {
            Ok(Object::Reference(res_id)) => {
                if let Some(ids) = indirect_resources {
                    ids.push(*res_id);
                }
                direct_resources_owner = None;
            }
            Ok(Object::Dictionary(_)) => direct_resources_owner = Some(node_id),
            _ => {}
        }
        Self {
            media_box: slot_step(doc, node_id, dict, b"MediaBox", self.media_box),
            crop_box: slot_step(doc, node_id, dict, b"CropBox", self.crop_box),
            resources: slot_step(doc, node_id, dict, b"Resources", self.resources),
            rotate: slot_step(doc, node_id, dict, b"Rotate", self.rotate),
            poppler_rotate,
            parent_matches_ancestors,
            direct_resources_owner,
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
    indirect_resources: Vec<ObjectId>,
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
                self.indirect_resources.truncate(res_len);
            }
            for &node_id in &ancestors[common..] {
                let (parent_id, base) = self
                    .frames
                    .last()
                    .map_or((None, PageTreeInheritedState::EMPTY), |f| (Some(f.0), f.1));
                let state =
                    base.advance(doc, parent_id, node_id, Some(&mut self.indirect_resources));
                self.frames
                    .push((node_id, state, self.indirect_resources.len()));
            }
        }
        match self.frames.last() {
            Some(&(parent_id, state, _)) => state.advance(doc, Some(parent_id), page_id, None),
            None => PageTreeInheritedState::root(doc, page_id),
        }
    }

    pub(crate) fn ancestor_indirect_resources(&self) -> &[ObjectId] {
        &self.indirect_resources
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
