use super::*;
use evb_native_support::bounded_io::record_deserialization_error;
pub use evb_pdf_reader::types::*;
use serde::de::DeserializeSeed;
use serde::Serialize;

fn deserialize_shape_items<'de, D, T>(deserializer: D) -> std::result::Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    deserialize_bounded_vec::<D, T, 4_096>(deserializer)
}

fn deserialize_shape_points<'de, D>(
    deserializer: D,
) -> std::result::Result<Vec<ShapePoint>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    deserialize_bounded_vec::<D, ShapePoint, MAX_SHAPE_MUTATION_POINTS>(deserializer)
}

struct BoundedShapeStrokeSeed {
    remaining_points: usize,
}

impl<'de> serde::de::DeserializeSeed<'de> for BoundedShapeStrokeSeed {
    type Value = Vec<ShapePoint>;

    fn deserialize<D>(self, deserializer: D) -> std::result::Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct BoundedShapeStrokeVisitor {
            remaining_points: usize,
        }

        impl<'de> serde::de::Visitor<'de> for BoundedShapeStrokeVisitor {
            type Value = Vec<ShapePoint>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("an array of bounded shape points")
            }

            fn visit_seq<A>(self, mut sequence: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: serde::de::SeqAccess<'de>,
            {
                let capacity = sequence.size_hint().unwrap_or(0).min(self.remaining_points);
                let mut points = Vec::with_capacity(capacity);
                while let Some(point) = sequence.next_element::<ShapePoint>()? {
                    if points.len() == self.remaining_points {
                        record_deserialization_error(NativeErrorCode::TooLarge);
                        return Err(serde::de::Error::custom(format!(
                            "shape strokes exceed the {MAX_SHAPE_MUTATION_POINTS}-point admission ceiling"
                        )));
                    }
                    points.push(point);
                }
                Ok(points)
            }
        }

        deserializer.deserialize_seq(BoundedShapeStrokeVisitor {
            remaining_points: self.remaining_points,
        })
    }
}

struct ShapeStrokesVisitor;

impl<'de> serde::de::Visitor<'de> for ShapeStrokesVisitor {
    type Value = Vec<Vec<ShapePoint>>;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("an array containing bounded shape strokes")
    }

    fn visit_seq<A>(self, mut sequence: A) -> std::result::Result<Self::Value, A::Error>
    where
        A: serde::de::SeqAccess<'de>,
    {
        let capacity = sequence
            .size_hint()
            .unwrap_or(0)
            .min(MAX_SHAPE_MUTATION_STROKES);
        let mut strokes = Vec::with_capacity(capacity);
        let mut point_count = 0usize;
        while strokes.len() < MAX_SHAPE_MUTATION_STROKES {
            let remaining_points = MAX_SHAPE_MUTATION_POINTS.saturating_sub(point_count);
            let Some(stroke) =
                sequence.next_element_seed(BoundedShapeStrokeSeed { remaining_points })?
            else {
                return Ok(strokes);
            };
            point_count = point_count.saturating_add(stroke.len());
            strokes.push(stroke);
        }

        if sequence.next_element::<serde::de::IgnoredAny>()?.is_some() {
            record_deserialization_error(NativeErrorCode::TooLarge);
            return Err(serde::de::Error::custom(format!(
                "array exceeds the {MAX_SHAPE_MUTATION_STROKES}-item admission ceiling"
            )));
        }
        Ok(strokes)
    }
}

fn deserialize_shape_strokes<'de, D>(
    deserializer: D,
) -> std::result::Result<Vec<Vec<ShapePoint>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    deserializer.deserialize_seq(ShapeStrokesVisitor)
}

fn deserialize_placed_images<'de, D>(
    deserializer: D,
) -> std::result::Result<Vec<PlacedImage>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    deserialize_bounded_vec::<D, PlacedImage, MAX_PLACED_IMAGE_MUTATIONS>(deserializer)
}

fn deserialize_placed_image_geometry_updates<'de, D>(
    deserializer: D,
) -> std::result::Result<Vec<PlacedImageGeometryUpdate>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    deserialize_bounded_vec::<D, PlacedImageGeometryUpdate, MAX_PLACED_IMAGE_GEOMETRY_UPDATES>(
        deserializer,
    )
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct NativeMutationContinuation {
    pub(crate) family: NativeMutationContinuationFamily,
    pub(crate) chunk_index: u32,
    pub(crate) chunk_count: u32,
    #[serde(default)]
    pub(crate) bookmark_path: Vec<u32>,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum NativeMutationContinuationFamily {
    Notes,
    #[serde(alias = "freeTextEditors")]
    TextBoxes,
    PageRotations,
    PageCrops,
    PageCropRemovals,
    PageLabels,
    Bookmarks,
    Shapes,
    Markup,
    PlacedImages,
}

pub(crate) const MAX_MARKUP_GEOMETRY_ITEMS: usize = 4_096;
pub(crate) const MAX_PLACED_IMAGE_MUTATIONS: usize = 16;
pub(crate) const MAX_PLACED_IMAGE_GEOMETRY_UPDATES: usize = 256;
pub(crate) const MAX_SHAPE_MUTATION_POINTS: usize = 95_000;
pub(crate) const MAX_SHAPE_MUTATION_STROKES: usize = 4_096;

fn deserialize_optional_markup_geometry<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<Vec<MarkerRect>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct OptionalMarkupGeometryVisitor;

    impl<'de> serde::de::Visitor<'de> for OptionalMarkupGeometryVisitor {
        type Value = Option<Vec<MarkerRect>>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("null or an array of text-markup geometry rectangles")
        }

        fn visit_none<E>(self) -> std::result::Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(None)
        }

        fn visit_some<D>(self, deserializer: D) -> std::result::Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            deserialize_bounded_vec::<D, MarkerRect, MAX_MARKUP_GEOMETRY_ITEMS>(deserializer)
                .map(|rects| Some(rects.into_iter().map(mark_on_page).collect()))
        }
    }

    deserializer.deserialize_option(OptionalMarkupGeometryVisitor)
}

fn deserialize_markup_hints<'de, D>(
    deserializer: D,
) -> std::result::Result<Vec<MarkupSubtypeHint>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct MarkupHintsVisitor;

    impl<'de> serde::de::Visitor<'de> for MarkupHintsVisitor {
        type Value = Vec<MarkupSubtypeHint>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("an array containing bounded text-markup hints")
        }

        fn visit_seq<A>(self, mut sequence: A) -> std::result::Result<Self::Value, A::Error>
        where
            A: serde::de::SeqAccess<'de>,
        {
            let capacity = sequence
                .size_hint()
                .unwrap_or(0)
                .min(MAX_MARKUP_SUBTYPE_HINTS);
            let mut hints = Vec::with_capacity(capacity);
            let mut geometry_count = 0usize;
            while let Some(hint) = sequence.next_element::<MarkupSubtypeHint>()? {
                if hints.len() == MAX_MARKUP_SUBTYPE_HINTS {
                    record_deserialization_error(NativeErrorCode::TooLarge);
                    return Err(serde::de::Error::custom(format!(
                        "array exceeds the {MAX_MARKUP_SUBTYPE_HINTS}-item admission ceiling"
                    )));
                }
                geometry_count = geometry_count
                    .checked_add(hint.markup_geometry.as_ref().map_or(0, Vec::len))
                    .ok_or_else(|| {
                        serde::de::Error::custom("text-markup geometry item count overflowed")
                    })?;
                if geometry_count > MAX_MARKUP_GEOMETRY_ITEMS {
                    record_deserialization_error(NativeErrorCode::TooLarge);
                    return Err(serde::de::Error::custom(format!(
                        "text-markup geometry exceeds the {MAX_MARKUP_GEOMETRY_ITEMS}-item admission ceiling"
                    )));
                }
                hints.push(hint);
            }
            Ok(hints)
        }
    }

    deserializer.deserialize_seq(MarkupHintsVisitor)
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PageRotationMutation {
    /// Zero-based page index, matching the renderer's native mutation schema.
    pub(crate) page_index: u32,
    /// Clockwise quarter-turn increment. The effective inherited rotation is
    /// normalized before this increment is applied.
    pub(crate) angle: i64,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PageCropMutation {
    /// Zero-based page index, matching `PageRotationMutation`.
    pub(crate) page_index: u32,
    pub(crate) top: f64,
    pub(crate) bottom: f64,
    pub(crate) left: f64,
    pub(crate) right: f64,
    #[serde(default)]
    pub(crate) physical: bool,
}

impl PageCropMutation {
    pub(crate) fn margins(self) -> CropMargins {
        CropMargins {
            top: self.top,
            bottom: self.bottom,
            left: self.left,
            right: self.right,
            physical: self.physical,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SplitPagesFile {
    /// Scan inspection reports page coordinates without the PDF's original
    /// decimal spellings. Direct split requests always give explicit boxes.
    #[serde(skip)]
    pub(crate) from_scan_inspection: bool,
    #[serde(deserialize_with = "deserialize_collection")]
    pub(crate) pages: Vec<SplitPageInstruction>,
    #[serde(default)]
    pub(crate) provenance_stamp_hex: Option<String>,
    #[serde(default)]
    pub(crate) catalog: SplitCatalog,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SplitPageInstruction {
    pub(crate) source_page_index: usize,
    pub(crate) rotation_quarter_turns: i64,
    /// A scan of the unsplit source can recover the exact original page box.
    /// Only kept_region decides whether to omit annotations.
    #[serde(default)]
    pub(crate) whole_page: bool,
    /// The part of the source page its outputs stand for, when somebody chose to
    /// leave the rest out. An annotation outside it stays out of the file; one that
    /// only a crop took off stays with the nearest output.
    #[serde(default)]
    pub(crate) kept_region: Option<TextLayerSourceRegion>,
    #[serde(deserialize_with = "deserialize_collection")]
    pub(crate) outputs: Vec<SplitPageOutput>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SplitPageOutput {
    pub(crate) crop_rect: SplitCropRect,
    #[serde(default)]
    pub(crate) content_transform: Option<SplitContentTransform>,
    /// The part of the source page this output owns, in unrotated source user
    /// space, when `cropRect` is wider than it. Paint outside it is clipped,
    /// and a note inside it is not copied to the other output of the page.
    #[serde(default)]
    pub(crate) source_clip_rect: Option<SplitCropRect>,
}

/// Scales the source page's own content into the output page box, so a page
/// that is physically smaller than the document it belongs to is enlarged
/// rather than parked in a corner of an enlarged sheet. `cropRect` is read in
/// the transformed space when this is present, which is where the caller
/// already laid the output out.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SplitContentTransform {
    pub(crate) scale: f64,
    pub(crate) translate_x: f64,
    pub(crate) translate_y: f64,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SplitCropRect {
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) width: f64,
    pub(crate) height: f64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct OcrCorrection {
    pub(crate) page_index: u32,
    #[serde(deserialize_with = "deserialize_collection")]
    pub(crate) words: Vec<OcrWordCorrection>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OcrWordCorrection {
    pub(crate) index: usize,
    pub(crate) before: String,
    pub(crate) after: String,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct NativeMutationsFile {
    #[serde(default)]
    #[serde(deserialize_with = "deserialize_collection")]
    pub(crate) updates: Vec<NoteTextUpdate>,
    #[serde(default)]
    #[serde(deserialize_with = "deserialize_collection")]
    pub(crate) geometry_updates: Vec<NoteGeometryUpdate>,
    #[serde(default)]
    #[serde(deserialize_with = "deserialize_collection")]
    pub(crate) notes: Vec<TextNote>,
    #[serde(default)]
    #[serde(deserialize_with = "deserialize_collection")]
    pub(crate) free_text_notes: Vec<FreeTextNote>,
    #[serde(default)]
    #[serde(rename = "textBoxes", alias = "freeTextEditors")]
    #[serde(deserialize_with = "deserialize_collection")]
    pub(crate) text_boxes: Vec<TextBoxMutation>,
    #[serde(default)]
    #[serde(deserialize_with = "deserialize_collection")]
    pub(crate) deletes: Vec<AnnotationDelete>,
    #[serde(default)]
    #[serde(deserialize_with = "deserialize_collection")]
    pub(crate) page_rotations: Vec<PageRotationMutation>,
    #[serde(default)]
    #[serde(deserialize_with = "deserialize_collection")]
    pub(crate) page_crops: Vec<PageCropMutation>,
    #[serde(default)]
    #[serde(deserialize_with = "deserialize_collection")]
    pub(crate) page_crop_removals: Vec<u32>,
    pub(crate) ocr_correction: Option<OcrCorrection>,
    pub(crate) page_labels: Option<PageLabelsMutation>,
    pub(crate) bookmarks: Option<BookmarksMutation>,
    pub(crate) opening_page: Option<OpeningPageMutation>,
    pub(crate) shapes: Option<ShapesMutation>,
    pub(crate) markup: Option<MarkupMutation>,
    #[serde(default)]
    #[serde(deserialize_with = "deserialize_placed_images")]
    pub(crate) placed_images: Vec<PlacedImage>,
    #[serde(default)]
    #[serde(deserialize_with = "deserialize_placed_image_geometry_updates")]
    pub(crate) placed_image_geometry_updates: Vec<PlacedImageGeometryUpdate>,
    #[serde(default)]
    pub(crate) continuation: Option<NativeMutationContinuation>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PlacedImageGeometryUpdate {
    #[serde(default)]
    pub(crate) author: Option<String>,
    #[serde(default)]
    pub(crate) source_image: Option<PdfAnnotationParseStampImage>,
    pub(crate) page_index: u32,
    #[serde(default)]
    pub(crate) stable_key: Option<String>,
    #[serde(default)]
    pub(crate) annotation_id: Option<String>,
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) width: f64,
    pub(crate) height: f64,
    #[serde(default)]
    pub(crate) rotation_degrees: Option<f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct NoteTextUpdate {
    pub(crate) object_number: u32,
    pub(crate) generation_number: u16,
    pub(crate) text: String,
    #[serde(default)]
    pub(crate) text_changed: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct NoteGeometryUpdate {
    pub(crate) object_number: u32,
    pub(crate) generation_number: u16,
    pub(crate) page_index: u32,
    #[serde(deserialize_with = "deserialize_mark_on_page")]
    pub(crate) marker_rect: MarkerRect,
    /// `None` leaves an imported note's existing color untouched. `Some(None)`
    /// removes `/C`, which represents the canonical null color.
    #[serde(default)]
    pub(crate) color: Option<Option<String>>,
    #[serde(default)]
    pub(crate) open: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct TextNote {
    #[serde(default)]
    pub(crate) recovery_data: Option<String>,
    pub(crate) page_index: u32,
    pub(crate) stable_key: String,
    pub(crate) text: String,
    #[serde(default)]
    pub(crate) text_changed: Option<bool>,
    #[serde(deserialize_with = "deserialize_mark_on_page")]
    pub(crate) marker_rect: MarkerRect,
    pub(crate) author: Option<String>,
    pub(crate) color: Option<String>,
    pub(crate) created_at: Option<u64>,
    #[serde(default)]
    pub(crate) open: bool,
}

/// Legacy mutation callers still send `freeTextNotes`. Keep the old Rust name
/// as an alias while `/Text` is now the only note representation written.
pub(crate) type FreeTextNote = TextNote;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PageLabelsMutation {
    pub(crate) total_pages: u32,
    #[serde(default)]
    #[serde(deserialize_with = "deserialize_collection")]
    pub(crate) ranges: Vec<PageLabelRange>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct BookmarkObjectRef {
    pub(crate) num: u32,
    pub(crate) gen: u16,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MutationBookmarkEntry {
    pub(crate) title: String,
    pub(crate) page_index: Option<u32>,
    #[serde(default)]
    pub(crate) page_y_ratio: Option<f64>,
    #[serde(default)]
    pub(crate) named_dest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) original_destination:
        Option<evb_native_support::pdf_catalog::BookmarkOriginalDestination>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) original_action: Option<evb_native_support::pdf_catalog::BookmarkActionValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) original_named_dest: Option<evb_native_support::pdf_catalog::BookmarkActionValue>,
    /// Indirect outline item in the source PDF whose `/A` entry is preserved
    /// verbatim when the reader did not change this bookmark's target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) source_action_item: Option<BookmarkObjectRef>,
    #[serde(default)]
    pub(crate) bold: bool,
    #[serde(default)]
    pub(crate) italic: bool,
    #[serde(default)]
    pub(crate) color: Option<String>,
    pub(crate) items: Vec<MutationBookmarkEntry>,
}

impl From<BookmarkEntry> for MutationBookmarkEntry {
    fn from(entry: BookmarkEntry) -> Self {
        Self {
            title: entry.title,
            page_index: entry.page_index,
            page_y_ratio: entry.page_y_ratio,
            named_dest: entry.named_dest,
            original_destination: entry.original_destination,
            original_action: entry.original_action,
            original_named_dest: entry.original_named_dest,
            source_action_item: None,
            bold: entry.bold,
            italic: entry.italic,
            color: entry.color,
            items: entry.items.into_iter().map(Self::from).collect(),
        }
    }
}

const MAX_MUTATION_BOOKMARK_ITEMS: usize = 5_000;
const MAX_MUTATION_BOOKMARK_DEPTH: usize = 64;
const MUTATION_BOOKMARK_FIELDS: &[&str] = &[
    "title",
    "pageIndex",
    "pageYRatio",
    "namedDest",
    "originalDestination",
    "originalAction",
    "originalNamedDest",
    "sourceActionItem",
    "bold",
    "italic",
    "color",
    "items",
];

struct MutationBookmarkBudget {
    items: usize,
}

struct MutationBookmarkSeed<'a> {
    budget: &'a mut MutationBookmarkBudget,
    depth: usize,
}

struct MutationBookmarkListSeed<'a> {
    budget: &'a mut MutationBookmarkBudget,
    depth: usize,
}

impl<'de, 'a> serde::de::DeserializeSeed<'de> for MutationBookmarkSeed<'a> {
    type Value = MutationBookmarkEntry;

    fn deserialize<D>(self, deserializer: D) -> std::result::Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct MutationBookmarkVisitor<'a> {
            budget: &'a mut MutationBookmarkBudget,
            depth: usize,
        }

        impl<'de, 'a> serde::de::Visitor<'de> for MutationBookmarkVisitor<'a> {
            type Value = MutationBookmarkEntry;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a bookmark object")
            }

            fn visit_map<M>(self, mut map: M) -> std::result::Result<Self::Value, M::Error>
            where
                M: serde::de::MapAccess<'de>,
            {
                let mut title = None;
                let mut page_index = None;
                let mut page_y_ratio = None;
                let mut named_dest = None;
                let mut original_destination = None;
                let mut original_action = None;
                let mut original_named_dest = None;
                let mut source_action_item = None;
                let mut bold = false;
                let mut italic = false;
                let mut color = None;
                let mut items = None;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "title" => title = Some(map.next_value()?),
                        "pageIndex" => page_index = Some(map.next_value()?),
                        "pageYRatio" => page_y_ratio = map.next_value()?,
                        "namedDest" => named_dest = map.next_value()?,
                        "originalDestination" => original_destination = map.next_value()?,
                        "originalAction" => original_action = map.next_value()?,
                        "originalNamedDest" => original_named_dest = map.next_value()?,
                        "sourceActionItem" => source_action_item = map.next_value()?,
                        "bold" => bold = map.next_value()?,
                        "italic" => italic = map.next_value()?,
                        "color" => color = map.next_value()?,
                        "items" => {
                            items = Some(map.next_value_seed(MutationBookmarkListSeed {
                                budget: self.budget,
                                depth: self.depth + 1,
                            })?);
                        }
                        _ => {
                            return Err(serde::de::Error::unknown_field(
                                &key,
                                MUTATION_BOOKMARK_FIELDS,
                            ));
                        }
                    }
                }
                Ok(MutationBookmarkEntry {
                    title: title.ok_or_else(|| serde::de::Error::missing_field("title"))?,
                    page_index: page_index.unwrap_or(None),
                    page_y_ratio,
                    named_dest,
                    original_destination,
                    original_action,
                    original_named_dest,
                    source_action_item,
                    bold,
                    italic,
                    color,
                    items: items.unwrap_or_default(),
                })
            }
        }

        if self.depth >= MAX_MUTATION_BOOKMARK_DEPTH {
            record_deserialization_error(NativeErrorCode::TooLarge);
            return Err(serde::de::Error::custom(format!(
                "bookmark tree exceeds the {MAX_MUTATION_BOOKMARK_DEPTH}-level admission ceiling"
            )));
        }
        if self.budget.items >= MAX_MUTATION_BOOKMARK_ITEMS {
            record_deserialization_error(NativeErrorCode::TooLarge);
            return Err(serde::de::Error::custom(format!(
                "bookmark tree exceeds the {MAX_MUTATION_BOOKMARK_ITEMS}-item admission ceiling"
            )));
        }
        self.budget.items += 1;
        deserializer.deserialize_map(MutationBookmarkVisitor {
            budget: self.budget,
            depth: self.depth,
        })
    }
}

impl<'de, 'a> serde::de::DeserializeSeed<'de> for MutationBookmarkListSeed<'a> {
    type Value = Vec<MutationBookmarkEntry>;

    fn deserialize<D>(self, deserializer: D) -> std::result::Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct MutationBookmarkListVisitor<'a> {
            budget: &'a mut MutationBookmarkBudget,
            depth: usize,
        }

        impl<'de, 'a> serde::de::Visitor<'de> for MutationBookmarkListVisitor<'a> {
            type Value = Vec<MutationBookmarkEntry>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a bounded bookmark array")
            }

            fn visit_seq<A>(self, mut sequence: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: serde::de::SeqAccess<'de>,
            {
                let capacity = sequence
                    .size_hint()
                    .unwrap_or(0)
                    .min(MAX_MUTATION_BOOKMARK_ITEMS);
                let mut items = Vec::with_capacity(capacity);
                while let Some(item) = sequence.next_element_seed(MutationBookmarkSeed {
                    budget: self.budget,
                    depth: self.depth,
                })? {
                    items.push(item);
                }
                Ok(items)
            }
        }

        deserializer.deserialize_seq(MutationBookmarkListVisitor {
            budget: self.budget,
            depth: self.depth,
        })
    }
}

fn deserialize_bounded_mutation_bookmark_items<'de, D>(
    deserializer: D,
) -> std::result::Result<Vec<MutationBookmarkEntry>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let mut budget = MutationBookmarkBudget { items: 0 };
    MutationBookmarkListSeed {
        budget: &mut budget,
        depth: 0,
    }
    .deserialize(deserializer)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct BookmarksMutation {
    pub(crate) total_pages: u32,
    pub(crate) untitled_label: String,
    #[serde(default)]
    #[serde(deserialize_with = "deserialize_bounded_mutation_bookmark_items")]
    pub(crate) items: Vec<MutationBookmarkEntry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct OpeningPageMutation {
    pub(crate) total_pages: u32,
    /// Zero-based page index (`0..total_pages`), or `None` to remove `/OpenAction`.
    /// Index `0` (page 1) also removes `/OpenAction` because page 1 is the PDF default.
    #[serde(default)]
    pub(crate) page_index: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ShapesMutation {
    pub(crate) total_pages: u32,
    #[serde(default)]
    pub(crate) rewrite_shape_state: bool,
    #[serde(default)]
    #[serde(deserialize_with = "deserialize_shape_items")]
    pub(crate) shapes: Vec<ShapeAnnotation>,
    #[serde(default)]
    #[serde(deserialize_with = "deserialize_shape_items")]
    pub(crate) deleted_annotation_ids: Vec<String>,
    #[serde(default)]
    #[serde(deserialize_with = "deserialize_shape_items")]
    pub(crate) deleted_stable_keys: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct MarkupMutation {
    #[serde(default)]
    #[serde(deserialize_with = "deserialize_markup_hints")]
    pub(crate) hints: Vec<MarkupSubtypeHint>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PlacedImage {
    #[serde(default)]
    pub(crate) author: Option<String>,
    pub(crate) page_index: u32,
    #[serde(default)]
    pub(crate) stable_key: Option<String>,
    #[serde(default)]
    pub(crate) annotation_id: Option<String>,
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) width: f64,
    pub(crate) height: f64,
    pub(crate) rotation_degrees: Option<f64>,
    pub(crate) mime_type: String,
    #[serde(default)]
    pub(crate) bytes_path: PathBuf,
    #[serde(default)]
    pub(crate) bytes_base64: Option<String>,
    #[serde(default)]
    pub(crate) bytes_source_index: Option<u32>,
    pub(crate) byte_length: u64,
    pub(crate) sha256: String,
    #[serde(skip)]
    pub(crate) validated_bytes: std::cell::RefCell<Option<Vec<u8>>>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct MarkupSubtypeHint {
    pub(crate) subtype: String,
    pub(crate) page_index: u32,
    #[serde(deserialize_with = "deserialize_mark_on_page")]
    pub(crate) marker_rect: MarkerRect,
    #[serde(default)]
    #[serde(deserialize_with = "deserialize_optional_markup_geometry")]
    pub(crate) markup_geometry: Option<Vec<MarkerRect>>,
    #[serde(default)]
    pub(crate) annotation_id: Option<String>,
    #[serde(default)]
    pub(crate) app_annotation_id: Option<String>,
    #[serde(default)]
    pub(crate) color: Option<String>,
    #[serde(default)]
    pub(crate) opacity: Option<f64>,
    #[serde(default)]
    pub(crate) contents: Option<String>,
    #[serde(default)]
    pub(crate) text_changed: Option<bool>,
    #[serde(default)]
    pub(crate) author: Option<String>,
    #[serde(default)]
    pub(crate) created_at: Option<u64>,
    #[serde(default)]
    pub(crate) modified_at: Option<u64>,
    #[serde(default)]
    pub(crate) id: Option<String>,
    #[serde(default)]
    pub(crate) page_markup_index: Option<u32>,
    #[serde(default)]
    pub(crate) source: Option<String>,
    #[serde(default)]
    pub(crate) recovery_data: Option<String>,
}

/// One identity report entry: the caller's canonical annotation identity and
/// the PDF object reference the writer produced for it. Every writer family
/// (markup, notes, text boxes, stamps and shapes) pushes into the same report.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AnnotationIdentityBinding {
    pub(crate) annotation_id: String,
    pub(crate) pdf_ref: String,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ShapePoint {
    pub(crate) x: f64,
    pub(crate) y: f64,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ShapeAnnotation {
    #[serde(default)]
    pub(crate) author: Option<String>,
    #[serde(rename = "type")]
    pub(crate) shape_type: String,
    pub(crate) page_index: u32,
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) width: f64,
    pub(crate) height: f64,
    #[serde(default)]
    pub(crate) x2: Option<f64>,
    #[serde(default)]
    pub(crate) y2: Option<f64>,
    pub(crate) color: String,
    #[serde(default)]
    pub(crate) fill_color: Option<String>,
    pub(crate) opacity: f64,
    pub(crate) stroke_width: f64,
    #[serde(default)]
    #[serde(deserialize_with = "deserialize_shape_points")]
    pub(crate) points: Vec<ShapePoint>,
    #[serde(default)]
    #[serde(deserialize_with = "deserialize_shape_strokes")]
    pub(crate) strokes: Vec<Vec<ShapePoint>>,
    #[serde(default)]
    pub(crate) annotation_id: Option<String>,
    #[serde(default)]
    pub(crate) stable_key: Option<String>,
    #[serde(default)]
    pub(crate) pdf_subtype: Option<String>,
    #[serde(default)]
    pub(crate) line_start_style: Option<String>,
    #[serde(default)]
    pub(crate) line_end_style: Option<String>,
    #[serde(default)]
    pub(crate) created_at: Option<u64>,
    #[serde(default)]
    pub(crate) modified_at: Option<u64>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AnnotationDelete {
    pub(crate) page_index: u32,
    pub(crate) object_number: Option<u32>,
    pub(crate) generation_number: Option<u16>,
    pub(crate) stable_key: Option<String>,
    pub(crate) created_at: Option<u64>,
}

#[cfg(test)]
mod protocol_schema_tests {
    use super::*;

    #[test]
    fn canonical_mutation_fixture_round_trips_and_rejects_unknown_fields() {
        let source = include_str!("../../protocol-fixtures/pdf-page-ops-save-mutations.json");
        let parsed: NativeMutationsFile = serde_json::from_str(source).unwrap();
        assert_eq!(parsed.text_boxes.len(), 1);
        assert_eq!(parsed.placed_images.len(), 1);

        let with_unknown = source.replacen("{", r#"{"unknownField":true,"#, 1);
        assert!(serde_json::from_str::<NativeMutationsFile>(&with_unknown).is_err());
    }

    #[test]
    fn shape_stroke_sidecars_reject_an_oversized_nested_collection() {
        let strokes = std::iter::repeat_n("[]", MAX_SHAPE_MUTATION_STROKES + 1)
            .collect::<Vec<_>>()
            .join(",");
        let source = format!(
            r##"{{"type":"polyline","pageIndex":0,"x":0.1,"y":0.1,"width":0.3,"height":0.3,"color":"#336699","opacity":1,"strokeWidth":1,"strokes":[{strokes}]}}"##,
        );

        let error = match serde_json::from_str::<ShapeAnnotation>(&source) {
            Ok(_) => panic!("the nested ink stroke array must be bounded during decoding"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("4096-item admission ceiling"));
    }

    #[test]
    fn shape_stroke_sidecars_reject_cumulative_points_during_decoding() {
        let point = r#"{"x":0.2,"y":0.2}"#;
        let stroke_point_count = MAX_SHAPE_MUTATION_POINTS / 2 + 1;
        let stroke = format!(
            "[{}]",
            std::iter::repeat_n(point, stroke_point_count)
                .collect::<Vec<_>>()
                .join(",")
        );
        let source = format!(
            r##"{{"type":"polyline","pageIndex":0,"x":0.1,"y":0.1,"width":0.3,"height":0.3,"color":"#336699","opacity":1,"strokeWidth":1,"strokes":[{stroke},{stroke}]}}"##,
        );

        let error = match serde_json::from_str::<ShapeAnnotation>(&source) {
            Ok(_) => panic!("cumulative stroke points must be bounded during decoding"),
            Err(error) => error,
        };
        assert!(error.to_string().contains(&format!(
            "shape strokes exceed the {MAX_SHAPE_MUTATION_POINTS}-point admission ceiling"
        )));
    }

    #[test]
    fn multi_shape_payload_at_100000_points_deserializes_cleanly() {
        let point = r#"{"x":0.2,"y":0.2}"#;
        let stroke = format!(
            "[{}]",
            std::iter::repeat_n(point, 20_000)
                .collect::<Vec<_>>()
                .join(",")
        );
        let shape = format!(
            r##"{{"type":"polyline","pageIndex":0,"x":0.1,"y":0.1,"width":0.3,"height":0.3,"color":"#336699","opacity":1,"strokeWidth":1,"pdfSubtype":"Ink","strokes":[{stroke}]}}"##,
        );
        let shapes = std::iter::repeat_n(shape.as_str(), 5)
            .collect::<Vec<_>>()
            .join(",");
        let source = format!(
            r#"{{"shapes":{{"totalPages":1,"rewriteShapeState":false,"shapes":[{shapes}],"deletedAnnotationIds":[],"deletedStableKeys":[]}}}}"#,
        );

        let parsed: NativeMutationsFile = serde_json::from_str(&source)
            .expect("a 100,000-point multi-shape payload must deserialize cleanly");
        let shapes_mutation = parsed.shapes.expect("shapes mutation must be present");
        assert_eq!(shapes_mutation.shapes.len(), 5);
        let total_points: usize = shapes_mutation
            .shapes
            .iter()
            .flat_map(|item| item.strokes.iter())
            .map(Vec::len)
            .sum();
        assert_eq!(total_points, 100_000);

        // 5 shapes * (1 shape + 1 stroke + 19,998 points) = 100,000 sidecar items (exact admission ceiling).
        let admissible_stroke = format!(
            "[{}]",
            std::iter::repeat_n(point, 19_998)
                .collect::<Vec<_>>()
                .join(",")
        );
        let admissible_shape = format!(
            r##"{{"type":"polyline","pageIndex":0,"x":0.1,"y":0.1,"width":0.3,"height":0.3,"color":"#336699","opacity":1,"strokeWidth":1,"pdfSubtype":"Ink","strokes":[{admissible_stroke}]}}"##,
        );
        let admissible_shapes = std::iter::repeat_n(admissible_shape.as_str(), 5)
            .collect::<Vec<_>>()
            .join(",");
        let admissible_source = format!(
            r#"{{"shapes":{{"totalPages":1,"rewriteShapeState":false,"shapes":[{admissible_shapes}],"deletedAnnotationIds":[],"deletedStableKeys":[]}}}}"#,
        );
        let admitted = input::read_native_mutations_bytes(admissible_source.as_bytes())
            .expect("a 100,000-item multi-shape boundary payload must pass native admission");
        let admitted_shapes = admitted.shapes.expect("admitted shapes must be present");
        assert_eq!(admitted_shapes.shapes.len(), 5);
        let admitted_points: usize = admitted_shapes
            .shapes
            .iter()
            .flat_map(|item| item.strokes.iter())
            .map(Vec::len)
            .sum();
        assert_eq!(admitted_points, 99_990);
    }

    fn build_grouped_page_tree_document(page_count: u32, group_size: u32) -> Document {
        assert!(page_count > 0 && group_size > 0);
        let mut doc = Document::with_version("1.5");
        let root_pages_id = doc.new_object_id();
        let mut branch_kids = Vec::new();
        let mut remaining = page_count;
        while remaining > 0 {
            let chunk = remaining.min(group_size);
            remaining -= chunk;
            let branch_id = doc.new_object_id();
            let mut leaf_kids = Vec::with_capacity(chunk as usize);
            for _ in 0..chunk {
                let page_id = doc.new_object_id();
                doc.objects.insert(
                    page_id,
                    Object::Dictionary(dictionary! {
                        "Type" => "Page",
                        "Parent" => branch_id,
                        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
                    }),
                );
                leaf_kids.push(Object::Reference(page_id));
            }
            doc.objects.insert(
                branch_id,
                Object::Dictionary(dictionary! {
                    "Type" => "Pages",
                    "Parent" => root_pages_id,
                    "Kids" => leaf_kids,
                    "Count" => i64::from(chunk),
                }),
            );
            branch_kids.push(Object::Reference(branch_id));
        }
        doc.objects.insert(
            root_pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => branch_kids,
                "Count" => i64::from(page_count),
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => root_pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        doc
    }

    #[test]
    fn validated_page_tree_scales_linearly_on_wide_non_flat_trees() {
        let mut reads_by_size = Vec::new();
        for page_count in [2_500_u32, 5_000_u32, 10_000_u32] {
            let doc = build_grouped_page_tree_document(page_count, 2);
            reset_page_tree_node_read_count();
            let validated = PageTreeResolver::validated(&doc).unwrap();
            let validate_reads = page_tree_node_read_count();
            assert_eq!(validated.page_count(), page_count);
            assert_eq!(
                validated.validated_pages().unwrap().len(),
                page_count as usize
            );
            // 1 root (new) + 1 root (walk) + P/2 branches + P leaves = 1.5*P + 2
            let expected_max = (page_count as usize) * 2 + 10;
            assert!(
                validate_reads <= expected_max,
                "expected O(P) reads for {page_count} pages, got {validate_reads}"
            );
            reads_by_size.push((page_count, validate_reads));

            // Subsequent ordinal lookups on a validated resolver take 0 tree reads.
            reset_page_tree_node_read_count();
            let first = validated.page_id(&doc, 1).unwrap();
            let mid = validated.page_id(&doc, page_count / 2).unwrap();
            let last = validated.page_id(&doc, page_count).unwrap();
            assert_eq!(page_tree_node_read_count(), 0);

            // Unvalidated resolver uses cached child prefixes + binary search.
            reset_page_tree_node_read_count();
            let resolver = PageTreeResolver::new(&doc).unwrap();
            assert_eq!(resolver.page_id(&doc, 1).unwrap(), first);
            assert_eq!(resolver.page_id(&doc, page_count / 2).unwrap(), mid);
            assert_eq!(resolver.page_id(&doc, page_count).unwrap(), last);
            for page in (1..=page_count).step_by(17) {
                assert_eq!(
                    resolver.page_id(&doc, page).unwrap(),
                    validated.page_id(&doc, page).unwrap()
                );
            }
            let cached_lookup_reads = page_tree_node_read_count();
            assert!(
                cached_lookup_reads <= (page_count as usize) * 2 + 10,
                "expected O(P) prefix-cached reads for {page_count} pages, got {cached_lookup_reads}"
            );
        }
        // 4x page count (2.5k -> 10k) must produce ~4x reads, never 16x (O(P^2)).
        let reads_2500 = reads_by_size[0].1;
        let reads_10000 = reads_by_size[2].1;
        assert!(
            reads_10000 <= reads_2500 * 5,
            "non-linear growth: 2.5k={reads_2500}, 10k={reads_10000}"
        );
    }

    #[test]
    fn validated_page_tree_rejects_cycles_count_mismatches_and_duplicate_leaves() {
        // 1. Cycle: root -> branch -> root
        let mut cyclic = build_grouped_page_tree_document(2, 2);
        let root_id = cyclic
            .catalog()
            .unwrap()
            .get(b"Pages")
            .unwrap()
            .as_reference()
            .unwrap();
        let branch_id = cyclic
            .get_dictionary(root_id)
            .unwrap()
            .get(b"Kids")
            .unwrap()
            .as_array()
            .unwrap()[0]
            .as_reference()
            .unwrap();
        cyclic
            .get_dictionary_mut(branch_id)
            .unwrap()
            .set("Kids", vec![Object::Reference(root_id)]);
        let err = PageTreeResolver::validated(&cyclic)
            .unwrap_err()
            .to_string();
        assert!(err.contains("cycle"), "expected cycle error, got: {err}");

        // 2. Intermediate count mismatch (even with cancelling siblings so root /Count matches!)
        let mut mismatched = build_grouped_page_tree_document(4, 2);
        let root_id = mismatched
            .catalog()
            .unwrap()
            .get(b"Pages")
            .unwrap()
            .as_reference()
            .unwrap();
        let kids = mismatched
            .get_dictionary(root_id)
            .unwrap()
            .get(b"Kids")
            .unwrap()
            .as_array()
            .unwrap()
            .clone();
        let branch_a = kids[0].as_reference().unwrap();
        let branch_b = kids[1].as_reference().unwrap();
        mismatched
            .get_dictionary_mut(branch_a)
            .unwrap()
            .set("Count", 1);
        mismatched
            .get_dictionary_mut(branch_b)
            .unwrap()
            .set("Count", 3);
        let err = PageTreeResolver::validated(&mismatched)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("declared 1 pages but contains 2"),
            "expected subtree count mismatch error, got: {err}"
        );

        // 3. Duplicate leaf referenced from two branches
        let mut dup = build_grouped_page_tree_document(4, 2);
        let root_id = dup
            .catalog()
            .unwrap()
            .get(b"Pages")
            .unwrap()
            .as_reference()
            .unwrap();
        let kids = dup
            .get_dictionary(root_id)
            .unwrap()
            .get(b"Kids")
            .unwrap()
            .as_array()
            .unwrap()
            .clone();
        let branch_a = kids[0].as_reference().unwrap();
        let branch_b = kids[1].as_reference().unwrap();
        let shared_leaf = dup
            .get_dictionary(branch_a)
            .unwrap()
            .get(b"Kids")
            .unwrap()
            .as_array()
            .unwrap()[0]
            .clone();
        let mut b_kids = dup
            .get_dictionary(branch_b)
            .unwrap()
            .get(b"Kids")
            .unwrap()
            .as_array()
            .unwrap()
            .clone();
        b_kids[0] = shared_leaf;
        dup.get_dictionary_mut(branch_b)
            .unwrap()
            .set("Kids", b_kids);
        let err = PageTreeResolver::validated(&dup).unwrap_err().to_string();
        assert!(
            err.contains("shares a node"),
            "expected duplicate leaf rejection, got: {err}"
        );

        // 4. Flat-count ambiguity: /Kids [A, empty /Pages, B, /Pages(C,D)] has kids.len() == Count == 4,
        // where direct indexing at ordinal 3 would return B instead of C.
        let mut ambiguous = Document::with_version("1.5");
        let root_id = ambiguous.new_object_id();
        let page_a = ambiguous.new_object_id();
        let empty_branch = ambiguous.new_object_id();
        let page_b = ambiguous.new_object_id();
        let pair_branch = ambiguous.new_object_id();
        let page_c = ambiguous.new_object_id();
        let page_d = ambiguous.new_object_id();
        for (pid, parent) in [
            (page_a, root_id),
            (page_b, root_id),
            (page_c, pair_branch),
            (page_d, pair_branch),
        ] {
            ambiguous.objects.insert(
                pid,
                Object::Dictionary(dictionary! {
                    "Type" => "Page",
                    "Parent" => parent,
                    "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
                }),
            );
        }
        ambiguous.objects.insert(
            empty_branch,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Parent" => root_id,
                "Kids" => Vec::<Object>::new(),
                "Count" => 0,
            }),
        );
        ambiguous.objects.insert(
            pair_branch,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Parent" => root_id,
                "Kids" => vec![Object::Reference(page_c), Object::Reference(page_d)],
                "Count" => 2,
            }),
        );
        ambiguous.objects.insert(
            root_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![
                    Object::Reference(page_a),
                    Object::Reference(empty_branch),
                    Object::Reference(page_b),
                    Object::Reference(pair_branch),
                ],
                "Count" => 4,
            }),
        );
        let catalog_id = ambiguous.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => root_id,
        });
        ambiguous.trailer.set("Root", catalog_id);
        let err = PageTreeResolver::validated(&ambiguous)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("its counts place another page"),
            "expected flat-count ambiguity rejection, got: {err}"
        );

        // Sparse unvalidated lookup must be independent of prior query order
        // (warming the prefix cache via page 2 or page 4 must not change what
        // page 3 or page 2 resolves to).
        let fresh = PageTreeResolver::new(&ambiguous).unwrap();
        let page3_alone = fresh.page_id(&ambiguous, 3).unwrap();
        let warmed = PageTreeResolver::new(&ambiguous).unwrap();
        let page2_first = warmed.page_id(&ambiguous, 2).unwrap();
        let page3_after_2 = warmed.page_id(&ambiguous, 3).unwrap();
        let page4_after_2 = warmed.page_id(&ambiguous, 4).unwrap();
        let reverse = PageTreeResolver::new(&ambiguous).unwrap();
        let page4_first = reverse.page_id(&ambiguous, 4).unwrap();
        let page2_after_4 = reverse.page_id(&ambiguous, 2).unwrap();
        assert_eq!(page3_after_2, page3_alone);
        assert_eq!(page2_after_4, page2_first);
        assert_eq!(page4_first, page4_after_2);
    }
}
