use super::*;

const MAX_NOTE_TEXT_UPDATES: usize = 256;
const MAX_NOTE_GEOMETRY_UPDATES: usize = 256;
const MAX_NOTE_CHANGES: usize = 256;
const MAX_NOTE_GEOMETRY_COLOR_BYTES: usize = 2_048;
const MAX_PAGE_LABEL_RANGES: usize = 2_048;

#[cfg(test)]
fn read_pages_file_with_limits(
    path: &Path,
    max_bytes: usize,
    max_items: usize,
) -> Result<Vec<u32>> {
    let bytes = read_file_bounded(path, max_bytes, "page selection file").map_err(|error| {
        if error.code == NativeErrorCode::Io {
            domain_error(NativeErrorCode::InvalidRequest, error.message)
        } else {
            Box::new(error)
        }
    })?;
    let contents = std::str::from_utf8(&bytes).map_err(|error| {
        domain_error(
            NativeErrorCode::InvalidRequest,
            format!("Invalid page selection file UTF-8: {error}"),
        )
    })?;
    let mut pages = Vec::new();
    for (index, line) in contents.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // A line holds one page number or an inclusive range `first-last`.
        let invalid = || format!("Invalid page number on line {}", index + 1);
        let (first, last) = trimmed.split_once('-').unwrap_or((trimmed, trimmed));
        let first = first.trim().parse::<u32>().map_err(|_| invalid())?;
        let last = last.trim().parse::<u32>().map_err(|_| invalid())?;
        if first == 0 || last < first {
            return Err(invalid().into());
        }
        for page in first..=last {
            if pages.len() == max_items {
                return Err(domain_error(
                    NativeErrorCode::TooLarge,
                    format!("Page selection exceeds the {max_items}-item admission ceiling"),
                ));
            }
            pages.push(page);
        }
    }
    if pages.is_empty() {
        return Err("At least one page must be selected".into());
    }
    Ok(pages)
}

pub(crate) fn validate_text_notes(notes: &[TextNote]) -> Result<()> {
    for note in notes {
        if note.stable_key.trim().is_empty() {
            return Err("Invalid text note stable key".into());
        }
        validate_marker_rect(note.marker_rect)?;
    }
    Ok(())
}

pub(crate) fn validate_free_text_notes(notes: &[FreeTextNote]) -> Result<()> {
    validate_text_notes(notes)
}

pub(crate) fn validate_annotation_deletes(deletes: &[AnnotationDelete]) -> Result<()> {
    for delete in deletes {
        let has_ref = delete.object_number.is_some() || delete.generation_number.is_some();
        let has_valid_ref = matches!(
            (delete.object_number, delete.generation_number),
            (Some(object_number), Some(_generation_number)) if object_number > 0
        );
        let has_stable_key = delete
            .stable_key
            .as_deref()
            .is_some_and(|stable_key| !stable_key.trim().is_empty());
        if (!has_stable_key || has_ref) && !has_valid_ref {
            return Err("Annotation delete must include a valid object ref or stable key".into());
        }
    }
    Ok(())
}

pub(crate) fn validate_note_geometry_updates(updates: &[NoteGeometryUpdate]) -> Result<()> {
    if updates.len() > MAX_NOTE_GEOMETRY_UPDATES {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            format!("Too many note geometry updates (maximum {MAX_NOTE_GEOMETRY_UPDATES})"),
        ));
    }
    for update in updates {
        if update.object_number == 0 {
            return Err("Invalid note geometry update object number".into());
        }
        validate_marker_rect(update.marker_rect)?;
        if let Some(Some(color)) = update.color.as_ref() {
            if color.len() > MAX_NOTE_GEOMETRY_COLOR_BYTES {
                return Err(domain_error(
                    NativeErrorCode::TooLarge,
                    format!(
                        "Note geometry color exceeds the {MAX_NOTE_GEOMETRY_COLOR_BYTES}-byte admission ceiling"
                    ),
                ));
            }
            if parse_pdf_color(Some(color)).is_none() {
                return Err("Invalid note geometry color".into());
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_page_labels_mutation(page_labels: &PageLabelsMutation) -> Result<()> {
    if page_labels.total_pages == 0 {
        return Err("Invalid page-label page count".into());
    }
    if page_labels.ranges.len() > MAX_PAGE_LABEL_RANGES {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            format!("Too many page-label ranges (maximum {MAX_PAGE_LABEL_RANGES})"),
        ));
    }
    for range in &page_labels.ranges {
        if range.start_page == 0 || range.start_number == 0 {
            return Err("Invalid page-label range".into());
        }
        if let Some(style) = range.style.as_deref() {
            if !matches!(style, "D" | "R" | "r" | "A" | "a") {
                return Err("Invalid page-label style".into());
            }
        }
    }
    Ok(())
}

pub(crate) fn count_bookmark_items(items: &[MutationBookmarkEntry]) -> usize {
    items.iter().fold(0usize, |total, item| {
        total
            .saturating_add(1)
            .saturating_add(count_bookmark_items(&item.items))
    })
}

pub(crate) fn validate_bookmark_items(items: &[MutationBookmarkEntry], depth: usize) -> Result<()> {
    if depth > 64 {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            "Bookmark tree is too deeply nested",
        ));
    }
    for item in items {
        if let Some(color) = item.color.as_deref() {
            if parse_pdf_color(Some(color)).is_none() {
                return Err("Invalid bookmark color".into());
            }
        }
        if let Some(action) = &item.original_action {
            bookmark_action_object(action)?;
        }
        if let Some(name) = &item.original_named_dest {
            bookmark_name_object(name)?;
        }
        if let Some(source_item) = item.source_action_item {
            if source_item.num == 0 {
                return Err("Invalid bookmark source action item reference".into());
            }
        }
        validate_bookmark_items(&item.items, depth + 1)?;
    }
    Ok(())
}

pub(crate) fn validate_opening_page_mutation(opening_page: &OpeningPageMutation) -> Result<()> {
    if opening_page.total_pages == 0 {
        return Err("Invalid opening-page page count".into());
    }
    if let Some(page_index) = opening_page.page_index {
        if page_index >= opening_page.total_pages {
            return Err("Invalid opening-page index".into());
        }
    }
    Ok(())
}

pub(crate) fn validate_bookmarks_mutation(bookmarks: &BookmarksMutation) -> Result<()> {
    if bookmarks.total_pages == 0 {
        return Err("Invalid bookmark page count".into());
    }
    if count_bookmark_items(&bookmarks.items) > 5_000 {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            "Too many bookmark items",
        ));
    }
    validate_bookmark_items(&bookmarks.items, 0)
}

pub(crate) fn is_unit_number(value: f64) -> bool {
    value.is_finite() && (0.0..=1.0).contains(&value)
}

/// The app stops a drag at the page edge only to within rounding.
const PAGE_EDGE_SLACK: f64 = 1e-6;

fn is_on_page(value: f64) -> bool {
    (-PAGE_EDGE_SLACK..=1.0 + PAGE_EDGE_SLACK).contains(&value)
}

/// A note or highlight that rounding alone took past the page edge ends at it.
pub(crate) fn deserialize_mark_on_page<'de, D>(
    deserializer: D,
) -> std::result::Result<MarkerRect, D::Error>
where
    D: serde::Deserializer<'de>,
{
    serde::Deserialize::deserialize(deserializer).map(mark_on_page)
}

pub(crate) fn mark_on_page(rect: MarkerRect) -> MarkerRect {
    let along = |start: f64, size: f64| {
        let start = if (-PAGE_EDGE_SLACK..0.0).contains(&start) {
            0.0
        } else {
            start
        };
        let end = start + size;
        if end > 1.0 && is_on_page(end) {
            (start, 1.0 - start - f64::EPSILON)
        } else {
            (start, size)
        }
    };
    let (left, width) = along(rect.left, rect.width);
    let (top, height) = along(rect.top, rect.height);
    MarkerRect {
        left,
        top,
        width,
        height,
    }
}

/// How far a line or drawing may reach, in page sizes. A finite number can still be too large for a
/// PDF, and one in a content stream takes a character for each digit.
const SHAPE_REACH: f64 = 10_000.0;
/// The reader stops earlier, as a move can take the far end of a mark to twice its distance.
pub(crate) const READ_SHAPE_REACH: f64 = SHAPE_REACH / 4.0;
/// The widest stroke of a shape, in points.
pub(crate) const MAX_SHAPE_STROKE_WIDTH: f64 = 1_000_000.0;

fn is_in_reach(value: f64) -> bool {
    value.abs() <= SHAPE_REACH
}

fn validate_shape_point(point: &ShapePoint, coordinate: fn(f64) -> bool) -> Result<()> {
    if !coordinate(point.x) || !coordinate(point.y) {
        return Err("Invalid shape point".into());
    }
    Ok(())
}

fn validate_shape_points(
    points: &[ShapePoint],
    min_len: usize,
    coordinate: fn(f64) -> bool,
) -> Result<()> {
    if points.len() < min_len {
        return Err("Shape has too few points".into());
    }
    for point in points {
        validate_shape_point(point, coordinate)?;
    }
    Ok(())
}

pub(crate) fn validate_shape_geometry(shape: &ShapeAnnotation) -> Result<()> {
    if !matches!(
        shape.shape_type.as_str(),
        "rectangle" | "circle" | "line" | "arrow" | "polyline" | "polygon"
    ) {
        return Err("Invalid shape type".into());
    }
    // A line or drawing may reach past the page edge: the reader hands out the points of a file as they
    // are, and Undo can bring such a mark back as a new one. Only rectangles are brought onto the page.
    let coordinate: fn(f64) -> bool = match shape.shape_type.as_str() {
        "rectangle" | "circle" => is_on_page,
        _ => is_in_reach,
    };
    if !coordinate(shape.x)
        || !coordinate(shape.y)
        || !shape.width.is_finite()
        || shape.width < 0.0
        || !shape.height.is_finite()
        || shape.height < 0.0
        || !(0.0..=MAX_SHAPE_STROKE_WIDTH).contains(&shape.stroke_width)
        || !is_unit_number(shape.opacity)
    {
        return Err("Invalid shape style or bounds".into());
    }
    if !is_transparent_shape_color(&shape.color)
        && (shape.color.trim().is_empty()
            || shape.color.eq_ignore_ascii_case("none")
            || parse_pdf_color(Some(&shape.color)).is_none())
    {
        return Err("Invalid shape color".into());
    }
    if let Some(fill_color) = shape.fill_color.as_deref() {
        if !fill_color.trim().is_empty()
            && !fill_color.eq_ignore_ascii_case("transparent")
            && !fill_color.eq_ignore_ascii_case("none")
            && parse_pdf_color(Some(fill_color)).is_none()
        {
            return Err("Invalid shape fill color".into());
        }
    }
    if let Some(pdf_subtype) = shape.pdf_subtype.as_deref() {
        if !matches!(
            pdf_subtype,
            "Square" | "Circle" | "Line" | "PolyLine" | "Polygon" | "Ink"
        ) {
            return Err("Invalid shape PDF subtype".into());
        }
    }
    for line_end_style in [
        shape.line_start_style.as_deref(),
        shape.line_end_style.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        if !matches!(line_end_style, "none" | "openArrow" | "closedArrow") {
            return Err("Invalid shape line ending style".into());
        }
    }

    match shape.shape_type.as_str() {
        "rectangle" | "circle" => {
            if shape.width <= 0.0
                || shape.height <= 0.0
                || !is_on_page(shape.x + shape.width)
                || !is_on_page(shape.y + shape.height)
            {
                return Err("Invalid rectangular shape geometry".into());
            }
        }
        "line" | "arrow" => {
            if !shape.x2.is_some_and(coordinate) || !shape.y2.is_some_and(coordinate) {
                return Err("Invalid line shape geometry".into());
            }
        }
        "polyline" if shape.pdf_subtype.as_deref() == Some("Ink") => {
            if shape.strokes.is_empty() {
                validate_shape_points(&shape.points, 2, coordinate)?;
            } else {
                for stroke in &shape.strokes {
                    validate_shape_points(stroke, 2, coordinate)?;
                }
            }
        }
        "polyline" | "polygon" => validate_shape_points(&shape.points, 2, coordinate)?,
        _ => {}
    }
    Ok(())
}

pub(crate) fn validate_shapes_mutation(shapes: &ShapesMutation) -> Result<()> {
    if shapes.total_pages == 0 {
        return Err("Invalid shape page count".into());
    }
    if shapes.shapes.len() > 4_096
        || shapes.deleted_annotation_ids.len() > 4_096
        || shapes.deleted_stable_keys.len() > 4_096
    {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            "Too many shape mutations",
        ));
    }
    let mut point_count = 0usize;
    for shape in &shapes.shapes {
        if shape.page_index >= shapes.total_pages {
            return Err("Shape page index is outside the mutation page count".into());
        }
        if shape.strokes.len() > MAX_SHAPE_MUTATION_STROKES {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                "Too many shape strokes per shape",
            ));
        }
        let shape_stroke_point_count = shape
            .strokes
            .iter()
            .try_fold(0usize, |total, stroke| total.checked_add(stroke.len()))
            .unwrap_or(usize::MAX);
        let shape_point_count = shape.points.len().saturating_add(shape_stroke_point_count);
        if shape_point_count > MAX_SHAPE_MUTATION_POINTS {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                "Too many shape points per shape",
            ));
        }
        point_count = point_count.saturating_add(shape_point_count);
        if point_count > MAX_COLLECTION_ITEMS {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                "Too many shape points",
            ));
        }
        validate_shape_geometry(shape)?;
    }
    Ok(())
}

pub(crate) fn is_supported_markup_subtype(subtype: &str) -> bool {
    matches!(
        subtype,
        "Highlight" | "Underline" | "StrikeOut" | "Squiggly"
    )
}

pub(crate) fn validate_markup_mutation(markup: &MarkupMutation) -> Result<()> {
    if markup.hints.len() > MAX_MARKUP_SUBTYPE_HINTS {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            "Too many text-markup mutations",
        ));
    }
    let geometry_count = markup.hints.iter().try_fold(0usize, |total, hint| {
        total
            .checked_add(hint.markup_geometry.as_ref().map_or(0, Vec::len))
            .ok_or_else(|| {
                domain_error(
                    NativeErrorCode::TooLarge,
                    "Text-markup geometry item count overflowed",
                )
            })
    })?;
    if geometry_count > MAX_MARKUP_GEOMETRY_ITEMS {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            "Too many text-markup geometry rectangles",
        ));
    }
    if markup.hints.is_empty() {
        return Err("Text-markup mutation must include at least one rewrite".into());
    }
    for hint in &markup.hints {
        if !is_supported_markup_subtype(&hint.subtype) {
            return Err("Invalid text-markup hint subtype".into());
        }
        if hint.opacity.is_some_and(|opacity| !is_unit_number(opacity)) {
            return Err("Invalid text-markup opacity".into());
        }
        validate_marker_rect(hint.marker_rect)?;
        if hint
            .markup_geometry
            .as_ref()
            .is_some_and(|rects| rects.len() > MAX_MARKUP_GEOMETRY_ITEMS)
        {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                "Too many text-markup geometry rectangles",
            ));
        }
        if let Some(rects) = &hint.markup_geometry {
            for rect in rects {
                validate_marker_rect(*rect)?;
            }
        }
        for value in [
            hint.annotation_id.as_deref(),
            hint.color.as_deref(),
            hint.id.as_deref(),
            hint.source.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            if value.len() > 2_048 {
                return Err(domain_error(
                    NativeErrorCode::TooLarge,
                    "Text-markup hint string is too long",
                ));
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_placed_images(images: &[PlacedImage]) -> Result<()> {
    if images.len() > MAX_PLACED_IMAGE_MUTATIONS {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            "Too many placed image mutations",
        ));
    }
    for image in images {
        if image
            .stable_key
            .as_deref()
            .is_some_and(|value| value.trim().is_empty() || value.len() > 2_048)
        {
            return Err("Invalid placed image stable key".into());
        }
        if image
            .annotation_id
            .as_deref()
            .is_some_and(|value| parse_pdf_object_ref(value).is_none())
        {
            return Err("Invalid placed image annotation id".into());
        }
        if !image.mime_type.eq_ignore_ascii_case("image/jpeg")
            && !image.mime_type.eq_ignore_ascii_case("image/png")
        {
            return Err("Native placed images only support PNG and JPEG payloads".into());
        }
        if ![image.x, image.y, image.width, image.height]
            .iter()
            .all(|value| value.is_finite())
            || image.width <= 0.0
            || image.height <= 0.0
            || !(0.0..=1.0).contains(&(image.x + image.width / 2.0))
            || !(0.0..=1.0).contains(&(image.y + image.height / 2.0))
        {
            return Err("Invalid placed image canonical rectangle".into());
        }
        // Actual rotated corners need the page dimensions and are admitted
        // by placed_image_geometry before the writer changes any objects.
        if image
            .rotation_degrees
            .is_some_and(|rotation| !rotation.is_finite())
        {
            return Err("Invalid placed image rotation".into());
        }
    }
    if images
        .iter()
        .any(|image| image.bytes_source_index.is_some())
    {
        // Host-source placed images are validated (size, sha256, and decoded
        // byte budget) and hydrated via `hydrate_placed_images_from_host_sources`.
        return Ok(());
    }
    let payloads = validate_placed_image_payloads(images)?;
    let mut decoded_bytes = 0_u64;
    for (image, bytes) in images.iter().zip(&payloads) {
        decoded_bytes =
            decoded_bytes.saturating_add(placed_raster_decoded_bytes(bytes, &image.mime_type)?);
        if decoded_bytes > MAX_PLACED_IMAGE_AGGREGATE_BYTES {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                "Placed images exceed the aggregate decoded-byte admission ceiling",
            ));
        }
    }
    for (image, bytes) in images.iter().zip(payloads) {
        *image.validated_bytes.borrow_mut() = Some(bytes);
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn read_native_mutations(path: &Path) -> Result<NativeMutationsFile> {
    let parsed: NativeMutationsFile = read_json_sidecar(path, "native PDF mutations")?;
    validate_native_mutations(parsed)
}

#[cfg(test)]
pub(crate) fn read_native_mutations_bytes(bytes: &[u8]) -> Result<NativeMutationsFile> {
    if bytes.len() > MAX_SIDECAR_BYTES {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            "Native PDF mutation payload exceeds the admission ceiling",
        ));
    }
    let parsed = evb_native_support::bounded_io::deserialize_json_slice(
        bytes,
        "native PDF mutation payload",
    )?;
    validate_native_mutations(parsed)
}

pub(crate) fn validate_native_mutations(
    parsed: NativeMutationsFile,
) -> Result<NativeMutationsFile> {
    if parsed.updates.is_empty()
        && parsed.geometry_updates.is_empty()
        && parsed.notes.is_empty()
        && parsed.free_text_notes.is_empty()
        && parsed.text_boxes.is_empty()
        && parsed.deletes.is_empty()
        && parsed.page_rotations.is_empty()
        && parsed.ocr_correction.is_none()
        && parsed.page_crops.is_empty()
        && parsed.page_crop_removals.is_empty()
        && parsed.page_labels.is_none()
        && parsed.bookmarks.is_none()
        && parsed.opening_page.is_none()
        && parsed.shapes.is_none()
        && parsed.markup.is_none()
        && parsed.placed_images.is_empty()
        && parsed.placed_image_geometry_updates.is_empty()
    {
        return Err("At least one native PDF mutation is required".into());
    }
    validate_native_mutation_continuation(&parsed)?;
    for update in &parsed.updates {
        if update.object_number == 0 {
            return Err("Invalid note update object number".into());
        }
    }
    validate_note_geometry_updates(&parsed.geometry_updates)?;
    validate_text_notes(&parsed.notes)?;
    validate_free_text_notes(&parsed.free_text_notes)?;
    validate_text_boxes(&parsed.text_boxes)?;
    validate_annotation_deletes(&parsed.deletes)?;
    let mut rotation_page_indices = HashSet::with_capacity(parsed.page_rotations.len());
    for rotation in &parsed.page_rotations {
        if !matches!(rotation.angle, 90 | 180 | 270) {
            return Err("Page rotation angle must be 90, 180, or 270 degrees".into());
        }
        if !rotation_page_indices.insert(rotation.page_index) {
            return Err("Page rotation mutation contains a duplicate page index".into());
        }
    }
    let mut crop_page_indices = HashSet::with_capacity(parsed.page_crops.len());
    for crop in &parsed.page_crops {
        validate_crop_margins(crop.margins())?;
        if !crop_page_indices.insert(crop.page_index) {
            return Err("Page crop mutation contains a duplicate page index".into());
        }
    }
    let mut crop_removal_page_indices = HashSet::with_capacity(parsed.page_crop_removals.len());
    for &page_index in &parsed.page_crop_removals {
        if !crop_removal_page_indices.insert(page_index) {
            return Err("Page crop removal mutation contains a duplicate page index".into());
        }
        if crop_page_indices.contains(&page_index) {
            return Err("Page cannot be both cropped and uncropped in the same mutation".into());
        }
    }
    let note_count = parsed
        .notes
        .len()
        .saturating_add(parsed.free_text_notes.len());
    validate_note_change_caps(
        parsed.updates.len(),
        parsed.geometry_updates.len(),
        note_count,
        parsed.deletes.len(),
    )?;
    if let Some(page_labels) = &parsed.page_labels {
        validate_page_labels_mutation(page_labels)?;
    }
    if let Some(bookmarks) = &parsed.bookmarks {
        validate_bookmarks_mutation(bookmarks)?;
    }
    if let Some(opening_page) = &parsed.opening_page {
        validate_opening_page_mutation(opening_page)?;
    }
    if let Some(shapes) = &parsed.shapes {
        validate_shapes_mutation(shapes)?;
    }
    if let Some(markup) = &parsed.markup {
        validate_markup_mutation(markup)?;
    }
    validate_placed_images(&parsed.placed_images)?;
    if parsed.placed_image_geometry_updates.len() > MAX_PLACED_IMAGE_GEOMETRY_UPDATES {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            "Too many placed image geometry updates",
        ));
    }
    validate_mutation_collection_budget(&[
        parsed.updates.len(),
        parsed.geometry_updates.len(),
        parsed.notes.len(),
        parsed.free_text_notes.len(),
        parsed.text_boxes.len(),
        parsed.deletes.len(),
        parsed.page_rotations.len(),
        parsed.page_crops.len(),
        parsed.page_crop_removals.len(),
        parsed.placed_images.len(),
        parsed.placed_image_geometry_updates.len(),
    ])?;
    validate_native_mutation_collection_budget(&parsed)?;
    validate_native_mutation_identity_budget(&parsed)?;
    validate_native_mutation_text_budget(&parsed)?;
    Ok(parsed)
}

fn validate_mutation_collection_budget(lengths: &[usize]) -> Result<()> {
    let total = lengths
        .iter()
        .try_fold(0usize, |total, length| total.checked_add(*length))
        .unwrap_or(usize::MAX);
    if total > MAX_COLLECTION_ITEMS {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            format!(
                "Mutation collections exceed the {MAX_COLLECTION_ITEMS}-item admission ceiling"
            ),
        ));
    }
    Ok(())
}

fn count_native_mutation_items(mutations: &NativeMutationsFile) -> usize {
    let mut total = 0usize;
    let mut add = |count: usize| {
        total = total
            .saturating_add(count)
            .min(MAX_COLLECTION_ITEMS.saturating_add(1));
    };

    add(mutations.updates.len());
    add(mutations.geometry_updates.len());
    add(mutations.notes.len());
    add(mutations.free_text_notes.len());
    add(mutations.text_boxes.len());
    add(mutations.deletes.len());
    add(mutations.page_rotations.len());
    if let Some(edit) = &mutations.ocr_correction {
        add(edit.words.len());
    }
    add(mutations.page_crops.len());
    add(mutations.page_crop_removals.len());
    if let Some(page_labels) = &mutations.page_labels {
        add(page_labels.ranges.len());
    }
    if let Some(bookmarks) = &mutations.bookmarks {
        add(count_bookmark_items(&bookmarks.items));
    }
    if mutations.opening_page.is_some() {
        add(1);
    }
    if let Some(shapes) = &mutations.shapes {
        add(shapes.shapes.len());
        add(shapes.deleted_annotation_ids.len());
        add(shapes.deleted_stable_keys.len());
        for shape in &shapes.shapes {
            add(shape.strokes.len());
            add(shape.points.len());
            for stroke in &shape.strokes {
                add(stroke.len());
            }
        }
    }
    if let Some(markup) = &mutations.markup {
        add(markup.hints.len());
        for hint in &markup.hints {
            add(hint.markup_geometry.as_ref().map_or(0, Vec::len));
        }
    }
    add(mutations.placed_images.len());
    add(mutations.placed_image_geometry_updates.len());
    total
}

fn validate_native_mutation_collection_budget(mutations: &NativeMutationsFile) -> Result<()> {
    if count_native_mutation_items(mutations) > MAX_COLLECTION_ITEMS {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            format!(
                "Native mutation sidecar exceeds the {MAX_COLLECTION_ITEMS}-item aggregate admission ceiling"
            ),
        ));
    }
    Ok(())
}

const MAX_CANONICAL_IDENTITY_BINDING_REF: &str = "4294967295 65535 R";

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct WorstCaseIdentityBinding<'a> {
    annotation_id: &'a str,
    pdf_ref: &'static str,
}

struct JsonByteCounter(usize);

impl Write for JsonByteCounter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(buf.len());
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct IdentityReportBudget {
    count: usize,
    report_bytes: usize,
}

impl IdentityReportBudget {
    fn new() -> Self {
        Self {
            count: 0,
            // Reserve the surrounding JSON array delimiters `[]`.
            report_bytes: 2,
        }
    }

    fn consume(&mut self, candidate: Option<&str>) -> Result<()> {
        let Some(annotation_id) = candidate.map(str::trim).filter(|value| !value.is_empty()) else {
            return Ok(());
        };
        let next_count = self.count.saturating_add(1);
        if next_count > MAX_ANNOTATION_IDENTITY_BINDINGS {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                format!(
                    "Native mutation sidecar exceeds the {MAX_ANNOTATION_IDENTITY_BINDINGS}-identity admission ceiling"
                ),
            ));
        }
        let mut entry_bytes = JsonByteCounter(0);
        serde_json::to_writer(
            &mut entry_bytes,
            &WorstCaseIdentityBinding {
                annotation_id,
                pdf_ref: MAX_CANONICAL_IDENTITY_BINDING_REF,
            },
        )?;
        let separator_bytes = usize::from(self.count > 0);
        let next_report_bytes = self
            .report_bytes
            .saturating_add(separator_bytes)
            .saturating_add(entry_bytes.0);
        if next_report_bytes > MAX_ANNOTATION_IDENTITY_REPORT_BYTES {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                format!(
                    "Native mutation sidecar exceeds the {MAX_ANNOTATION_IDENTITY_REPORT_BYTES}-byte identity report admission ceiling"
                ),
            ));
        }
        self.count = next_count;
        self.report_bytes = next_report_bytes;
        Ok(())
    }

    fn consume_new_annotation(
        &mut self,
        primary_identity: Option<&str>,
        fallback_identity: Option<&str>,
        existing_annotation_id: Option<&str>,
    ) -> Result<()> {
        if existing_annotation_id
            .and_then(parse_pdf_object_ref)
            .is_some()
        {
            return Ok(());
        }
        let candidate = primary_identity
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .or_else(|| {
                fallback_identity
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
            });
        self.consume(candidate)
    }
}

fn is_new_native_text_note(stable_key: &str) -> bool {
    let bytes = stable_key.trim().as_bytes();
    !(bytes.len() >= 4 && bytes[..4].eq_ignore_ascii_case(b"ann:")
        || bytes.len() >= 3 && bytes[..3].eq_ignore_ascii_case(b"nm:"))
}

fn validate_native_mutation_identity_budget(mutations: &NativeMutationsFile) -> Result<()> {
    let mut budget = IdentityReportBudget::new();
    if let Some(markup) = &mutations.markup {
        for hint in &markup.hints {
            if !matches!(hint.source.as_deref(), Some("editor" | "editor-live"))
                || hint
                    .annotation_id
                    .as_deref()
                    .and_then(parse_pdf_object_ref)
                    .is_some()
            {
                continue;
            }
            budget.consume(hint.app_annotation_id.as_deref())?;
        }
    }
    for note in mutations
        .notes
        .iter()
        .chain(mutations.free_text_notes.iter())
    {
        if is_new_native_text_note(&note.stable_key) {
            budget.consume(Some(&note.stable_key))?;
        }
    }
    for editor in &mutations.text_boxes {
        budget.consume_new_annotation(
            Some(&editor.stable_key),
            None,
            editor.annotation_id.as_deref(),
        )?;
    }
    if let Some(shapes) = &mutations.shapes {
        for shape in &shapes.shapes {
            budget.consume_new_annotation(
                shape.stable_key.as_deref(),
                shape.annotation_id.as_deref(),
                shape.annotation_id.as_deref(),
            )?;
        }
    }
    for image in &mutations.placed_images {
        budget.consume_new_annotation(
            image.stable_key.as_deref(),
            image.annotation_id.as_deref(),
            image.annotation_id.as_deref(),
        )?;
    }
    Ok(())
}

fn validate_note_change_caps(
    updates: usize,
    geometry_updates: usize,
    text_notes: usize,
    deletes: usize,
) -> Result<()> {
    if updates > MAX_NOTE_TEXT_UPDATES {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            format!("Too many note text updates (maximum {MAX_NOTE_TEXT_UPDATES})"),
        ));
    }
    if geometry_updates > MAX_NOTE_GEOMETRY_UPDATES {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            format!("Too many note geometry updates (maximum {MAX_NOTE_GEOMETRY_UPDATES})"),
        ));
    }
    if text_notes > MAX_NOTE_CHANGES || deletes > MAX_NOTE_CHANGES {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            format!("Too many note changes (maximum {MAX_NOTE_CHANGES} per family)"),
        ));
    }
    let total = updates
        .checked_add(geometry_updates)
        .and_then(|value| value.checked_add(text_notes))
        .and_then(|value| value.checked_add(deletes))
        .unwrap_or(usize::MAX);
    if total > MAX_NOTE_CHANGES {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            format!("Too many note changes (maximum {MAX_NOTE_CHANGES})"),
        ));
    }
    Ok(())
}

fn validate_native_mutation_continuation(mutations: &NativeMutationsFile) -> Result<()> {
    let Some(continuation) = mutations.continuation.as_ref() else {
        return Ok(());
    };
    if continuation.chunk_count < 2
        || continuation.chunk_index == 0
        || continuation.chunk_index >= continuation.chunk_count
    {
        return Err(domain_error(
            NativeErrorCode::InvalidRequest,
            "Invalid native mutation continuation bounds",
        ));
    }
    if continuation.bookmark_path.len() > 64
        || continuation
            .bookmark_path
            .iter()
            .any(|index| *index >= u32::try_from(MAX_COLLECTION_ITEMS).unwrap_or(u32::MAX))
        || continuation.family != NativeMutationContinuationFamily::Bookmarks
            && !continuation.bookmark_path.is_empty()
    {
        return Err(domain_error(
            NativeErrorCode::InvalidRequest,
            "Invalid native bookmark continuation path",
        ));
    }
    let has_family_payload = match continuation.family {
        NativeMutationContinuationFamily::Notes => {
            !mutations.updates.is_empty()
                || !mutations.geometry_updates.is_empty()
                || !mutations.notes.is_empty()
                || !mutations.free_text_notes.is_empty()
                || !mutations.deletes.is_empty()
        }
        NativeMutationContinuationFamily::TextBoxes => !mutations.text_boxes.is_empty(),
        NativeMutationContinuationFamily::PageRotations => !mutations.page_rotations.is_empty(),
        NativeMutationContinuationFamily::PageCrops => !mutations.page_crops.is_empty(),
        NativeMutationContinuationFamily::PageCropRemovals => {
            !mutations.page_crop_removals.is_empty()
        }
        NativeMutationContinuationFamily::PageLabels => mutations.page_labels.is_some(),
        NativeMutationContinuationFamily::Bookmarks => mutations.bookmarks.is_some(),
        NativeMutationContinuationFamily::Shapes => mutations.shapes.is_some(),
        NativeMutationContinuationFamily::Markup => mutations.markup.is_some(),
        NativeMutationContinuationFamily::PlacedImages => !mutations.placed_images.is_empty(),
    };
    if !has_family_payload {
        return Err(domain_error(
            NativeErrorCode::InvalidRequest,
            "Native mutation continuation does not contain its family payload",
        ));
    }
    Ok(())
}

fn consume_text_bytes(total: &mut usize, value: &str) -> Result<()> {
    *total = total.checked_add(value.len()).unwrap_or(usize::MAX);
    if *total > MAX_AGGREGATE_TEXT_BYTES {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            format!("Mutation text exceeds the {MAX_AGGREGATE_TEXT_BYTES}-byte admission ceiling"),
        ));
    }
    Ok(())
}

fn consume_bookmark_text(total: &mut usize, items: &[MutationBookmarkEntry]) -> Result<()> {
    for item in items {
        consume_text_bytes(total, &item.title)?;
        for value in [item.named_dest.as_deref(), item.color.as_deref()]
            .into_iter()
            .flatten()
        {
            consume_text_bytes(total, value)?;
        }
        consume_bookmark_text(total, &item.items)?;
    }
    Ok(())
}

fn validate_native_mutation_text_budget(mutations: &NativeMutationsFile) -> Result<()> {
    let mut total = 0usize;
    for update in &mutations.updates {
        consume_text_bytes(&mut total, &update.text)?;
    }
    for update in &mutations.geometry_updates {
        if let Some(Some(color)) = update.color.as_ref() {
            consume_text_bytes(&mut total, color)?;
        }
    }
    for note in mutations
        .notes
        .iter()
        .chain(mutations.free_text_notes.iter())
    {
        consume_text_bytes(&mut total, &note.stable_key)?;
        consume_text_bytes(&mut total, &note.text)?;
        for value in [note.author.as_deref(), note.color.as_deref()]
            .into_iter()
            .flatten()
        {
            consume_text_bytes(&mut total, value)?;
        }
    }
    for editor in &mutations.text_boxes {
        consume_text_bytes(&mut total, &editor.stable_key)?;
        if let Some(annotation_id) = editor.annotation_id.as_deref() {
            consume_text_bytes(&mut total, annotation_id)?;
        }
        consume_text_bytes(&mut total, &editor.text)?;
        if let Some(author) = editor.author.as_deref() {
            consume_text_bytes(&mut total, author)?;
        }
    }
    for delete in &mutations.deletes {
        if let Some(stable_key) = delete.stable_key.as_deref() {
            consume_text_bytes(&mut total, stable_key)?;
        }
    }
    if let Some(labels) = &mutations.page_labels {
        for range in &labels.ranges {
            consume_text_bytes(&mut total, &range.prefix)?;
            if let Some(style) = range.style.as_deref() {
                consume_text_bytes(&mut total, style)?;
            }
        }
    }
    if let Some(bookmarks) = &mutations.bookmarks {
        consume_text_bytes(&mut total, &bookmarks.untitled_label)?;
        consume_bookmark_text(&mut total, &bookmarks.items)?;
    }
    if let Some(shapes) = &mutations.shapes {
        for shape in &shapes.shapes {
            for value in [
                Some(shape.shape_type.as_str()),
                Some(shape.color.as_str()),
                shape.fill_color.as_deref(),
                shape.annotation_id.as_deref(),
                shape.stable_key.as_deref(),
                shape.pdf_subtype.as_deref(),
                shape.line_start_style.as_deref(),
                shape.line_end_style.as_deref(),
            ]
            .into_iter()
            .flatten()
            {
                consume_text_bytes(&mut total, value)?;
            }
        }
        for value in shapes
            .deleted_annotation_ids
            .iter()
            .chain(&shapes.deleted_stable_keys)
        {
            consume_text_bytes(&mut total, value)?;
        }
    }
    if let Some(markup) = &mutations.markup {
        for hint in &markup.hints {
            consume_text_bytes(&mut total, &hint.subtype)?;
            for value in [
                hint.annotation_id.as_deref(),
                hint.color.as_deref(),
                hint.id.as_deref(),
                hint.source.as_deref(),
            ]
            .into_iter()
            .flatten()
            {
                consume_text_bytes(&mut total, value)?;
            }
        }
    }
    for image in &mutations.placed_images {
        consume_text_bytes(&mut total, &image.mime_type)?;
        consume_text_bytes(&mut total, &image.bytes_path.to_string_lossy())?;
        consume_text_bytes(&mut total, &image.sha256)?;
    }
    Ok(())
}

pub(crate) const MAX_PASSWORD_BYTES: usize = 4 * 1024;
const DEFAULT_MUTATION_MODIFIED_AT: &str = "D:19700101000000Z";

// Stream flat and enveloped requests into the same typed mutation decoder.
// In particular, never buffer recursive bookmarks in serde Value/Content.
struct MutationPayload(NativeMutationsFile, Option<String>);

impl<'de> serde::Deserialize<'de> for MutationPayload {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        use serde::{
            de::{Error, MapAccess, Visitor},
            Deserialize,
        };
        struct PayloadVisitor;
        impl<'de> Visitor<'de> for PayloadVisitor {
            type Value = MutationPayload;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a native mutation object or typed envelope")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut fields = MutationFields {
                    map,
                    pending: None,
                    date: None,
                };
                let first = fields.next_field()?;
                let mutations = if first.as_deref() == Some("mutations") {
                    let mutations: NativeMutationsFile = fields.map.next_value()?;
                    if fields.next_field()?.is_some() {
                        return Err(A::Error::custom(
                            "Native mutation envelope contains an unknown field",
                        ));
                    }
                    mutations
                } else {
                    fields.pending = first;
                    NativeMutationsFile::deserialize(serde::de::value::MapAccessDeserializer::new(
                        &mut fields,
                    ))?
                };
                Ok(MutationPayload(
                    mutations,
                    fields.date.map(|(_, value)| value),
                ))
            }
        }
        deserializer.deserialize_map(PayloadVisitor)
    }
}

struct MutationFields<A> {
    map: A,
    pending: Option<String>,
    date: Option<(String, String)>,
}

impl<'de, A: serde::de::MapAccess<'de>> MutationFields<A> {
    fn next_field(&mut self) -> std::result::Result<Option<String>, A::Error> {
        use serde::de::Error;
        while let Some(key) = self.map.next_key::<String>()? {
            if key != "modifiedAt" && key != "modified_at" {
                return Ok(Some(key));
            }
            if self
                .date
                .as_ref()
                .is_some_and(|(previous, _)| previous != &key)
            {
                return Err(A::Error::custom(
                    "Native mutation payload contains duplicate modified-at keys",
                ));
            }
            self.date = Some((key, self.map.next_value::<String>()?));
        }
        Ok(None)
    }
}

impl<'de, A: serde::de::MapAccess<'de>> serde::de::MapAccess<'de> for &mut MutationFields<A> {
    type Error = A::Error;
    fn next_key_seed<K: serde::de::DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> std::result::Result<Option<K::Value>, Self::Error> {
        let key = match self.pending.take() {
            Some(key) => Some(key),
            None => self.next_field()?,
        };
        key.map(|key| seed.deserialize(serde::de::value::StringDeserializer::<A::Error>::new(key)))
            .transpose()
    }
    fn next_value_seed<V: serde::de::DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        self.map.next_value_seed(seed)
    }
}

pub(crate) fn parse_mutation_payload(payload: &[u8]) -> Result<(NativeMutationsFile, String)> {
    if payload.len() > MAX_SIDECAR_BYTES {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            "Native mutation payload exceeds the byte admission ceiling",
        ));
    }
    let MutationPayload(mutations, modified_at) =
        evb_native_support::bounded_io::deserialize_json_slice(payload, "native mutation payload")?;
    let modified_at = modified_at.unwrap_or_else(|| DEFAULT_MUTATION_MODIFIED_AT.to_string());
    validate_pdf_date(&modified_at)?;
    Ok((validate_native_mutations(mutations)?, modified_at))
}

pub(crate) fn validate_pdf_date(value: &str) -> Result<()> {
    let bytes = value.as_bytes();
    let has_valid_prefix =
        bytes.len() >= 16 && &bytes[..2] == b"D:" && bytes[2..16].iter().all(u8::is_ascii_digit);
    let calendar_is_valid = if has_valid_prefix {
        let year = parse_pdf_date_digits(&bytes[2..6]);
        let month = parse_pdf_date_digits(&bytes[6..8]);
        let day = parse_pdf_date_digits(&bytes[8..10]);
        let hour = parse_pdf_date_digits(&bytes[10..12]);
        let minute = parse_pdf_date_digits(&bytes[12..14]);
        let second = parse_pdf_date_digits(&bytes[14..16]);
        match (year, month, day, hour, minute, second) {
            (Some(year), Some(month), Some(day), Some(hour), Some(minute), Some(second)) => {
                let days_in_month = match month {
                    1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
                    4 | 6 | 9 | 11 => 30,
                    2 if year % 400 == 0 || (year % 4 == 0 && year % 100 != 0) => 29,
                    2 => 28,
                    _ => 0,
                };
                days_in_month > 0
                    && day >= 1
                    && day <= days_in_month
                    && hour <= 23
                    && minute <= 59
                    && second <= 59
            }
            _ => false,
        }
    } else {
        false
    };
    let suffix_is_valid = match bytes.get(16..) {
        Some([]) | Some(b"Z") => true,
        Some([sign, hour_tens, hour_ones, b'\'', minute_tens, minute_ones, b'\''])
            if (*sign == b'+' || *sign == b'-')
                && hour_tens.is_ascii_digit()
                && hour_ones.is_ascii_digit()
                && minute_tens.is_ascii_digit()
                && minute_ones.is_ascii_digit() =>
        {
            let hour = u32::from(*hour_tens - b'0') * 10 + u32::from(*hour_ones - b'0');
            let minute = u32::from(*minute_tens - b'0') * 10 + u32::from(*minute_ones - b'0');
            hour <= 23 && minute <= 59
        }
        _ => false,
    };
    if !calendar_is_valid || !suffix_is_valid {
        return Err("Native mutation modifiedAt is not a valid PDF date".into());
    }
    Ok(())
}

fn parse_pdf_date_digits(bytes: &[u8]) -> Option<u32> {
    bytes.iter().try_fold(0_u32, |value, byte| {
        byte.is_ascii_digit()
            .then_some(value * 10 + u32::from(*byte - b'0'))
    })
}

#[cfg(test)]
mod bounded_input_tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn ink_shape_with_strokes(strokes: Vec<Vec<ShapePoint>>) -> ShapeAnnotation {
        ShapeAnnotation {
            author: None,
            shape_type: "polyline".to_string(),
            page_index: 0,
            x: 0.1,
            y: 0.1,
            width: 0.3,
            height: 0.3,
            x2: None,
            y2: None,
            color: "#336699".to_string(),
            fill_color: None,
            opacity: 1.0,
            stroke_width: 1.0,
            points: Vec::new(),
            strokes,
            annotation_id: None,
            stable_key: Some("sec-006-ink".to_string()),
            pdf_subtype: Some("Ink".to_string()),
            line_start_style: None,
            line_end_style: None,
            created_at: None,
            modified_at: None,
        }
    }

    fn unit_shape_points(count: usize) -> Vec<ShapePoint> {
        (0..count).map(|_| ShapePoint { x: 0.2, y: 0.2 }).collect()
    }

    fn temp_path(label: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "evb-page-ops-{label}-{}-{nonce}",
            std::process::id()
        ))
    }

    #[test]
    fn page_selection_admission_reports_typed_byte_and_item_limits() {
        let path = temp_path("page-selection-limit");
        fs::write(&path, b"1\n2\n").unwrap();

        for error in [
            read_pages_file_with_limits(&path, 3, 10).unwrap_err(),
            read_pages_file_with_limits(&path, 16, 1).unwrap_err(),
        ] {
            let native = error.downcast_ref::<NativeError>().unwrap();
            assert_eq!(native.code, NativeErrorCode::TooLarge);
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn native_mutation_bytes_and_file_accept_full_reference_depth() {
        let node = r#"{"title":"Nested","pageIndex":null,"originalDestination":{"sourceTarget":{"num":3,"gen":0},"kind":"Fit","coordinates":[]},"items":["#;
        let source = format!(
            r#"{{"bookmarks":{{"totalPages":1,"untitledLabel":"Untitled","items":[{}{}]}}}}"#,
            node.repeat(64),
            "]}".repeat(64)
        );
        assert!(read_native_mutations_bytes(source.as_bytes()).is_ok());
        let path = temp_path("reference-depth");
        fs::write(&path, source).unwrap();
        assert!(read_native_mutations(&path).is_ok());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_long_bookmark_title_of_the_file_does_not_stop_a_save() {
        let source = format!(
            r#"{{"bookmarks":{{"totalPages":1,"untitledLabel":"Untitled","items":[{{"title":"{}","pageIndex":0,"items":[]}}]}}}}"#,
            "a".repeat(100_000)
        );
        read_native_mutations_bytes(source.as_bytes()).unwrap();
    }

    #[test]
    fn typescript_save_packets_cross_native_admission() {
        use crate::placed_images::sha256_hex;

        // Replay the TypeScript policy output without requiring Node in Rust CI.
        // The Vitest "mixed note and rotation sidecars" case pins these same wire digests.
        let note_update =
            |number| format!(r#"{{"objectNumber":{number},"generationNumber":0,"text":"Edited"}}"#);
        let first_packet = format!(
            r#"{{"updates":[{}],"pageRotations":[{{"pageIndex":0,"angle":90}}]}}"#,
            (1..=256).map(note_update).collect::<Vec<_>>().join(","),
        );
        let next_packet = format!(
            r#"{{"continuation":{{"family":"notes","chunkIndex":1,"chunkCount":2}},"updates":[{}]}}"#,
            note_update(257),
        );
        assert_eq!(
            sha256_hex(first_packet.as_bytes()),
            "6bca566a6d0ffc8fc49d556d5dcb5c3af58a255c5194e35571886497c0edbf5b"
        );
        assert_eq!(
            sha256_hex(next_packet.as_bytes()),
            "220f1355bd265fa783e82b3f5111798dc92c7c4bec38cdc85b254cc08e23b6ef"
        );
        let first = read_native_mutations_bytes(first_packet.as_bytes()).unwrap();
        assert!(first.continuation.is_none());
        assert_eq!(first.updates.len(), 256);
        assert_eq!(first.page_rotations.len(), 1);
        assert_eq!(first.page_rotations[0].angle, 90);

        let next = read_native_mutations_bytes(next_packet.as_bytes()).unwrap();
        let continuation = next.continuation.unwrap();
        assert!(continuation.family == NativeMutationContinuationFamily::Notes);
        assert_eq!((continuation.chunk_index, continuation.chunk_count), (1, 2));
        assert_eq!(next.updates.len(), 1);
        assert_eq!(next.updates[0].object_number, 257);

        let bad_family = next_packet.replacen(r#""family":"notes""#, r#""family":"""#, 1);
        let error = read_native_mutations_bytes(bad_family.as_bytes())
            .err()
            .expect("an empty continuation family must fail native admission");
        assert_eq!(
            error.downcast_ref::<NativeError>().unwrap().code,
            NativeErrorCode::InvalidRequest
        );
    }

    #[test]
    fn native_admission_enforces_merged_identity_report_budgets() {
        let merged_packet = |shape_count: usize, shape_id_len: usize, note_id: &str| {
            let shapes = (0..shape_count)
                .map(|index| {
                    let id = format!("shape-{index}");
                    let id = format!("{id}{}", "x".repeat(shape_id_len - id.len()));
                    format!(
                        r##"{{"type":"rectangle","pageIndex":0,"x":0.1,"y":0.2,"width":0.3,"height":0.2,"color":"#336699","opacity":0.5,"strokeWidth":3,"stableKey":"{id}"}}"##
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            let note_id_json = serde_json::to_string(note_id).unwrap();
            format!(
                r#"{{"freeTextNotes":[{{"pageIndex":0,"stableKey":{note_id_json},"text":"Editor note","markerRect":{{"left":0.1,"top":0.2,"width":0.0016,"height":0.0016}},"open":true}}],"shapes":{{"totalPages":1,"rewriteShapeState":true,"shapes":[{shapes}],"deletedAnnotationIds":[],"deletedStableKeys":[]}}}}"#
            )
        };

        // Exact-fit packets matching TypeScript's 4,096-identity and 262,144-byte budgets pass.
        for (shape_count, shape_id_len, note_id_len) in [(4_095, 10, 10), (2_047, 78, 77)] {
            let note_id = format!("note{}", "x".repeat(note_id_len - 4));
            let packet = merged_packet(shape_count, shape_id_len, &note_id);
            let admitted = read_native_mutations_bytes(packet.as_bytes()).unwrap();
            assert_eq!(admitted.free_text_notes.len(), 1);
            assert_eq!(admitted.shapes.unwrap().shapes.len(), shape_count);
        }

        // One-over packets (4,097 identities and 262,145 report bytes) fail with TooLarge.
        for (shape_count, shape_id_len, note_id_len, expected_fragment) in [
            (4_096, 10, 10, "4096-identity admission ceiling"),
            (
                2_047,
                78,
                78,
                "262144-byte identity report admission ceiling",
            ),
        ] {
            let note_id = format!("note{}", "x".repeat(note_id_len - 4));
            let packet = merged_packet(shape_count, shape_id_len, &note_id);
            let error = read_native_mutations_bytes(packet.as_bytes())
                .err()
                .expect("a merged packet exceeding the identity report budget must fail admission");
            let error = error.downcast_ref::<NativeError>().unwrap();
            assert_eq!(error.code, NativeErrorCode::TooLarge);
            assert!(
                error.message.contains(expected_fragment),
                "unexpected identity budget error: {}",
                error.message
            );
        }

        // JSON-escaped characters count their escaped UTF-8 length in the worst-case report budget.
        let exact_escaped_note = format!(r#"note{}"x"#, "x".repeat(70));
        assert_eq!(exact_escaped_note.len(), 76);
        assert!(read_native_mutations_bytes(
            merged_packet(2_047, 78, &exact_escaped_note).as_bytes()
        )
        .is_ok());

        let one_over_escaped_note = format!(r#"note{}"x"#, "x".repeat(71));
        assert_eq!(one_over_escaped_note.len(), 77);
        let escaped_error = read_native_mutations_bytes(
            merged_packet(2_047, 78, &one_over_escaped_note).as_bytes(),
        )
        .err()
        .expect("JSON escaping pushing the worst-case report to 262,145 bytes must fail admission");
        assert_eq!(
            escaped_error.downcast_ref::<NativeError>().unwrap().code,
            NativeErrorCode::TooLarge
        );
    }

    #[test]
    fn native_admission_identity_budget_excludes_existing_annotations() {
        let shapes = (0..4_096)
            .map(|index| {
                format!(
                    r##"{{"type":"rectangle","pageIndex":0,"x":0.1,"y":0.2,"width":0.3,"height":0.2,"color":"#336699","opacity":0.5,"strokeWidth":3,"stableKey":"shape-{index}"}}"##
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        // 4,096 new shapes plus existing ann:/nm: notes, an existing PDF-ref text box, and a
        // pdf-source markup hint still total exactly 4,096 expected identities.
        let packet = format!(
            r#"{{"freeTextNotes":[{{"pageIndex":0,"stableKey":"ann:0:12R0","text":"Existing","markerRect":{{"left":0.1,"top":0.2,"width":0.0016,"height":0.0016}},"open":true}},{{"pageIndex":0,"stableKey":"NM:existing","text":"Existing","markerRect":{{"left":0.1,"top":0.2,"width":0.0016,"height":0.0016}},"open":true}}],"textBoxes":[{{"pageIndex":0,"stableKey":"box-existing","annotationId":"42R0","text":"Existing","rect":[1,1,20,20],"rotation":0,"fontSize":12,"color":[0,0,0]}}],"markup":{{"hints":[{{"subtype":"Highlight","pageIndex":0,"markerRect":{{"left":0.1,"top":0.2,"width":0.3,"height":0.1}},"source":"pdf","appAnnotationId":"pdf-markup-1"}}]}},"shapes":{{"totalPages":1,"rewriteShapeState":true,"shapes":[{shapes}],"deletedAnnotationIds":[],"deletedStableKeys":[]}}}}"#
        );
        let admitted = read_native_mutations_bytes(packet.as_bytes()).unwrap();
        assert_eq!(admitted.shapes.unwrap().shapes.len(), 4_096);
    }

    #[test]
    fn native_admission_rejects_one_over_the_merged_weighted_item_budget() {
        let packet = |last_point_count| {
            let shapes = [20_000, 20_000, 20_000, 20_000, last_point_count]
                .map(|count| {
                    let point = r#"{"x":0.2,"y":0.2}"#;
                    let points = format!("{point},").repeat(count - 1);
                    format!(
                        r##"{{"type":"polyline","pageIndex":0,"x":0.1,"y":0.2,"width":0.3,"height":0.2,"color":"#336699","opacity":0.5,"strokeWidth":3,"points":[{points}{point}]}}"##
                    )
                })
                .join(",");
            format!(
                r#"{{"pageRotations":[{{"pageIndex":0,"angle":90}}],"shapes":{{"totalPages":1,"rewriteShapeState":true,"shapes":[{shapes}],"deletedAnnotationIds":[],"deletedStableKeys":[]}}}}"#
            )
        };
        assert!(read_native_mutations_bytes(packet(19_994).as_bytes()).is_ok());
        let error = read_native_mutations_bytes(packet(19_995).as_bytes())
            .err()
            .expect("a merged packet with 100,001 items must fail native admission");
        let error = error.downcast_ref::<NativeError>().unwrap();
        assert_eq!(error.code, NativeErrorCode::TooLarge);
        assert!(error
            .message
            .contains("100000-item aggregate admission ceiling"));
    }

    #[test]
    fn native_mutation_decode_rejects_a_deep_bookmark_tree_without_stack_overflow() {
        let path = temp_path("deep-bookmark");
        let mut source =
            String::from(r#"{"bookmarks":{"totalPages":1,"untitledLabel":"Untitled","items":["#);
        for index in 0..100_000 {
            source.push_str(&format!(
                r#"{{"title":"Bookmark {index}","pageIndex":0,"originalDestination":{{"sourceTarget":{{"num":3,"gen":0}},"kind":"Fit","coordinates":[]}},"pageYRatio":null,"namedDest":null,"bold":false,"italic":false,"color":null,"items":["#
            ));
        }
        for _ in 0..100_000 {
            source.push_str("]}");
        }
        source.push_str("]}}");
        fs::write(&path, &source).unwrap();
        let bytes_error = read_native_mutations_bytes(source.as_bytes())
            .err()
            .unwrap();
        assert_eq!(
            bytes_error.downcast_ref::<NativeError>().unwrap().code,
            NativeErrorCode::TooLarge
        );

        let error = match read_native_mutations(&path) {
            Ok(_) => panic!("deep bookmark mutations must be rejected before native output"),
            Err(error) => error,
        };
        let native_error = error
            .downcast_ref::<NativeError>()
            .expect("sidecar decode failures should carry a native error");
        assert_eq!(native_error.code, NativeErrorCode::TooLarge);
        assert!(
            native_error.message.contains("64-level admission ceiling"),
            "unexpected deep bookmark error: {}",
            native_error.message
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn native_mutation_collection_budget_counts_nested_shape_geometry() {
        let shapes = (0..5)
            .map(|_| ink_shape_with_strokes(vec![unit_shape_points(MAX_COLLECTION_ITEMS / 5 - 1)]))
            .collect::<Vec<_>>();
        let mutations = NativeMutationsFile {
            shapes: Some(ShapesMutation {
                total_pages: 1,
                rewrite_shape_state: true,
                shapes,
                deleted_annotation_ids: vec!["deleted-shape".to_string()],
                deleted_stable_keys: Vec::new(),
            }),
            ..NativeMutationsFile::default()
        };

        validate_shapes_mutation(mutations.shapes.as_ref().unwrap())
            .expect("each shape and the aggregate point count should be individually bounded");
        let error = validate_native_mutation_collection_budget(&mutations)
            .expect_err("nested shape geometry must count toward the request budget");
        let native_error = error
            .downcast_ref::<NativeError>()
            .expect("aggregate budget errors should carry a native error");
        assert_eq!(native_error.code, NativeErrorCode::TooLarge);
        assert!(native_error.message.contains("aggregate admission ceiling"));
    }

    #[test]
    fn native_mutations_accept_the_text_boxes_alias_but_reject_both_keys() {
        let editor = r#"{"pageIndex":0,"stableKey":"box","text":"text","rect":[1,1,20,20],"rotation":0,"fontSize":12,"color":[0,0,0]}"#;
        let canonical = format!(r#"{{"textBoxes":[{editor}]}}"#);
        let legacy = format!(r#"{{"freeTextEditors":[{editor}]}}"#);
        let duplicate = format!(r#"{{"textBoxes":[{editor}],"freeTextEditors":[{editor}]}}"#);

        let mut canonical: NativeMutationsFile = serde_json::from_str(&canonical).unwrap();
        assert_eq!(canonical.text_boxes.len(), 1);
        let legacy: NativeMutationsFile = serde_json::from_str(&legacy).unwrap();
        assert_eq!(legacy.text_boxes.len(), 1);
        let error = match serde_json::from_str::<NativeMutationsFile>(&duplicate) {
            Ok(_) => panic!("canonical and legacy text-box keys must not coexist"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("duplicate field"));

        canonical.text_boxes[0].annotation_id = Some("not-a-pdf-reference".to_string());
        let error = validate_text_boxes(&canonical.text_boxes).unwrap_err();
        assert_eq!(error.to_string(), "Invalid text box annotation id");
    }

    fn note_geometry_update(color: String) -> NoteGeometryUpdate {
        NoteGeometryUpdate {
            object_number: 1,
            generation_number: 0,
            page_index: 0,
            marker_rect: MarkerRect {
                left: 0.1,
                top: 0.1,
                width: 0.01,
                height: 0.01,
            },
            color: Some(Some(color)),
            open: None,
        }
    }

    #[test]
    fn note_geometry_color_is_bounded_before_color_parsing() {
        let color = "x".repeat(MAX_NOTE_GEOMETRY_COLOR_BYTES + 1);
        let error = validate_note_geometry_updates(&[note_geometry_update(color)])
            .expect_err("oversized note geometry colors must be rejected before parsing");
        let native_error = error
            .downcast_ref::<NativeError>()
            .expect("oversized color errors should carry a native error");
        assert_eq!(native_error.code, NativeErrorCode::TooLarge);
        assert!(native_error.message.contains("Note geometry color"));
    }

    #[test]
    fn note_geometry_colors_count_toward_the_text_budget() {
        let color = "x".repeat(MAX_NOTE_GEOMETRY_COLOR_BYTES);
        let geometry_updates = (0..=MAX_AGGREGATE_TEXT_BYTES / color.len())
            .map(|_| note_geometry_update(color.clone()))
            .collect::<Vec<_>>();

        let mutations = NativeMutationsFile {
            geometry_updates,
            ..NativeMutationsFile::default()
        };
        let error = validate_native_mutation_text_budget(&mutations)
            .expect_err("native mutations must count geometry colors in the text budget");
        let native_error = error
            .downcast_ref::<NativeError>()
            .expect("text budget errors should carry a native error");
        assert_eq!(native_error.code, NativeErrorCode::TooLarge);
    }

    #[test]
    fn native_ink_shape_limits_bound_strokes_and_points_per_shape() {
        let point = ShapePoint { x: 0.2, y: 0.2 };
        let too_many_strokes = ink_shape_with_strokes(vec![
            vec![point.clone(), point.clone()];
            MAX_SHAPE_MUTATION_STROKES + 1
        ]);
        let stroke_error = validate_shapes_mutation(&ShapesMutation {
            total_pages: 1,
            rewrite_shape_state: true,
            shapes: vec![too_many_strokes],
            deleted_annotation_ids: Vec::new(),
            deleted_stable_keys: Vec::new(),
        })
        .expect_err("an ink shape must reject an oversized stroke collection");
        assert!(stroke_error.to_string().contains("shape strokes"));

        let half_point_count = MAX_SHAPE_MUTATION_POINTS / 2 + 1;
        let too_many_points = ink_shape_with_strokes(vec![
            unit_shape_points(half_point_count),
            unit_shape_points(half_point_count),
        ]);
        let point_error = validate_shapes_mutation(&ShapesMutation {
            total_pages: 1,
            rewrite_shape_state: true,
            shapes: vec![too_many_points],
            deleted_annotation_ids: Vec::new(),
            deleted_stable_keys: Vec::new(),
        })
        .expect_err("an ink shape must reject an oversized per-shape point collection");
        assert!(point_error.to_string().contains("points per shape"));
    }

    #[test]
    fn accepts_complex_ink_and_dense_highlight_and_refuses_hostile_oversized_mutations() {
        // 50,000-point ink shape and 2,000-quad highlight both pass individual and aggregate validation.
        let complex_ink = NativeMutationsFile {
            shapes: Some(ShapesMutation {
                total_pages: 1,
                rewrite_shape_state: true,
                shapes: vec![ink_shape_with_strokes(vec![unit_shape_points(50_000)])],
                deleted_annotation_ids: Vec::new(),
                deleted_stable_keys: Vec::new(),
            }),
            ..NativeMutationsFile::default()
        };
        validate_native_mutations(complex_ink)
            .expect("50,000-point ink shape must pass save admission");

        let rect = MarkerRect {
            left: 0.1,
            top: 0.2,
            width: 0.2,
            height: 0.01,
        };
        let dense_highlight = NativeMutationsFile {
            markup: Some(MarkupMutation {
                hints: vec![MarkupSubtypeHint {
                    subtype: "Highlight".to_string(),
                    page_index: 0,
                    marker_rect: rect,
                    markup_geometry: Some(vec![rect; 2_000]),
                    app_annotation_id: None,
                    annotation_id: None,
                    author: None,
                    color: Some("#ffdf40".to_string()),
                    // Far more than a text field of 65,536 characters: a comment is saved whole.
                    contents: Some("x".repeat(300_000)),
                    text_changed: None,
                    created_at: None,
                    modified_at: None,
                    id: None,
                    page_markup_index: None,
                    source: None,
                    opacity: Some(0.5),
                    recovery_data: None,
                }],
            }),
            ..NativeMutationsFile::default()
        };
        validate_native_mutations(dense_highlight)
            .expect("2,000-quad highlight with a long comment must pass save admission");

        // Hostile oversized ink (MAX_SHAPE_MUTATION_POINTS + 1) and highlight (MAX_MARKUP_GEOMETRY_ITEMS + 1)
        // must still be refused with TooLarge.
        let hostile_ink = NativeMutationsFile {
            shapes: Some(ShapesMutation {
                total_pages: 1,
                rewrite_shape_state: true,
                shapes: vec![ink_shape_with_strokes(vec![unit_shape_points(
                    MAX_SHAPE_MUTATION_POINTS + 1,
                )])],
                deleted_annotation_ids: Vec::new(),
                deleted_stable_keys: Vec::new(),
            }),
            ..NativeMutationsFile::default()
        };
        let err = validate_native_mutations(hostile_ink)
            .err()
            .expect("hostile ink refused");
        assert_eq!(
            err.downcast_ref::<NativeError>().map(|e| e.code),
            Some(NativeErrorCode::TooLarge)
        );

        let hostile_highlight = NativeMutationsFile {
            markup: Some(MarkupMutation {
                hints: vec![MarkupSubtypeHint {
                    subtype: "Highlight".to_string(),
                    page_index: 0,
                    marker_rect: rect,
                    markup_geometry: Some(vec![rect; MAX_MARKUP_GEOMETRY_ITEMS + 1]),
                    app_annotation_id: None,
                    annotation_id: None,
                    author: None,
                    color: Some("#ffdf40".to_string()),
                    contents: None,
                    text_changed: None,
                    created_at: None,
                    modified_at: None,
                    id: None,
                    page_markup_index: None,
                    source: None,
                    opacity: Some(0.5),
                    recovery_data: None,
                }],
            }),
            ..NativeMutationsFile::default()
        };
        let err = validate_native_mutations(hostile_highlight)
            .err()
            .expect("hostile highlight refused");
        assert_eq!(
            err.downcast_ref::<NativeError>().map(|e| e.code),
            Some(NativeErrorCode::TooLarge)
        );
    }
}
