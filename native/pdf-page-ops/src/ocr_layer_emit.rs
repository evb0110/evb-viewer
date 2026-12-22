//! Emits and prepends a structured EVB OCR text layer content stream.

use super::*;
use crate::ocr_layer::layout;
use lopdf::content::Operation as ContentOperation;

/// The layer's content: in text space (the displayed page's points, raster
/// pixels scaled by `scale`) mapped by `matrix`, one invisible text object per
/// block, `T*` before each later line, and each word drawn over its box.
pub(crate) fn layer_content(
    layer: &OcrStructuredPageLayer,
    matrix: [f64; 6],
    scale: (f64, f64),
    fonts: &OcrPageFonts,
) -> Result<LayerContent> {
    let mut content = LayerContent::default();
    content.push(ContentOperation::new("q", Vec::new()))?;
    content.push(placement_cm(matrix)?)?;
    let mut prev_bottom_edge = None;
    for (block_index, block) in layer.blocks.iter().enumerate() {
        let has_block_mark = block.role.is_some();
        if let Some(role) = block.role {
            let mut props = Dictionary::new();
            props.set("Role", Object::Name(role.pdf_name().to_vec()));
            if let Some(level) = block.heading_level {
                props.set("Level", Object::Integer(i64::from(level)));
            }
            if let Some(cell) = block.table_cell {
                props.set("TableId", Object::Integer(i64::from(cell.table_id)));
                props.set("Row", Object::Integer(i64::from(cell.row)));
                props.set("Col", Object::Integer(i64::from(cell.col)));
                if let Some(row_span) = cell.row_span {
                    props.set("RowSpan", Object::Integer(i64::from(row_span)));
                }
                if let Some(col_span) = cell.col_span {
                    props.set("ColSpan", Object::Integer(i64::from(col_span)));
                }
            }
            content.push(ContentOperation::new(
                "BDC",
                vec![
                    Object::Name(crate::ocr_layer::OCR_BLOCK_MARKED_TAG.to_vec()),
                    Object::Dictionary(props),
                ],
            ))?;
        }
        content.push(ContentOperation::new("BT", Vec::new()))?;
        content.push(ContentOperation::new("Tr", vec![3.into()]))?;
        for (index, line) in block.lines.iter().enumerate() {
            if index > 0 {
                content.push(ContentOperation::new("T*", Vec::new()))?;
            }
            if line.paragraph_break == Some(true) {
                content.push(ContentOperation::new(
                    "MP",
                    vec![Object::Name(
                        crate::ocr_layer::OCR_PARAGRAPH_BREAK_TAG.to_vec(),
                    )],
                ))?;
            }
            let next_line = block.lines.get(index + 1).or_else(|| {
                layer
                    .blocks
                    .get(block_index + 1)
                    .and_then(|next_block| next_block.lines.first())
            });
            let (frames, next_prev_edge) = layout::layout_line_word_frames(
                line,
                layer.raster_height_px,
                scale,
                prev_bottom_edge,
                next_line,
            );
            prev_bottom_edge = next_prev_edge;
            for (word, frame) in line.words.iter().zip(&frames) {
                layout::word_operations(word, frame, fonts, &mut content)?;
            }
        }
        content.push(ContentOperation::new("ET", Vec::new()))?;
        if has_block_mark {
            content.push(ContentOperation::new("EMC", Vec::new()))?;
        }
    }
    content.push(ContentOperation::new("Q", Vec::new()))?;
    Ok(content)
}

/// Replaces a page's OCR text with `layer`, which holds words. The new layer
/// becomes the page's first content stream. The layer's coordinates assume
/// the default graphics state, and the page may leave a cm, clip or text state
/// open, so a layer appended after the page's content would be drawn through
/// it. Placed first, the layer starts in the default state; the page's own
/// streams keep their painting.
pub(crate) fn replace_page_ocr_text(
    incremental: &mut IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
    page_id: ObjectId,
    matrix: [f64; 6],
    scale: (f64, f64),
    layer: &OcrStructuredPageLayer,
    font_cache: &mut OcrFontCache,
    strip_mode: StripHiddenText,
) -> Result<bool> {
    let stripped = strip_previous_ocr_text(incremental, structural, page_id, strip_mode)?;
    let fonts = name_ocr_fonts(
        incremental,
        structural,
        page_id,
        &stripped,
        layer,
        font_cache,
    )?;
    let content = layer_content(layer, matrix, scale, &fonts)?;
    let mut stream = Stream::new(
        Dictionary::new(),
        [
            EVB_OCR_LAYER_BEGIN,
            content.bytes.as_slice(),
            EVB_OCR_LAYER_END,
        ]
        .concat(),
    );
    stream.compress()?;
    let layer_id = incremental.new_document.add_object(stream);
    let mut contents = incremental.new_document.get_page_contents(page_id);
    contents.insert(0, layer_id);
    incremental.new_document.get_dictionary_mut(page_id)?.set(
        "Contents",
        Object::Array(contents.into_iter().map(Object::Reference).collect()),
    );
    Ok(content.uses_actual_text)
}
