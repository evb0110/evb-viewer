//! Change only word shows in the dedicated EVB invisible stream. A new
//! stream belongs to this page alone, even when two pages share contents.
use super::*;
use crate::split_pages::PdfMatrix;

pub(crate) fn target(
    document: &impl PdfObjectSource,
    edit: &OcrCorrection,
) -> Result<(ObjectId, ObjectId)> {
    let pages = PageLookup::new(document, document.located_pages())?;
    let page = pages.page_id(
        document,
        edit.page_index.checked_add(1).ok_or("Invalid OCR page")?,
    )?;
    let contents = document
        .resolved(document.dictionary(page)?.get(b"Contents")?)?
        .as_array()?;
    let first = contents
        .first()
        .ok_or("Missing OCR stream")?
        .as_reference()?;
    Ok((page, first))
}

pub(crate) fn apply(document: &mut impl PdfObjectStore, edit: &OcrCorrection) -> Result<()> {
    let (page, first) = target(document, edit)?;
    let bytes = plain_stream_with_limit(
        document.object(first)?.as_stream()?,
        MAX_OCR_CONTENT_STREAM_BYTES,
    )?;
    if !is_evb_ocr_layer_stream(&bytes) || edit.words.is_empty() {
        return Err("Expected a dedicated EVB OCR layer and corrections".into());
    }
    let content = parse_complete_content_with_inline_images(&bytes)?.0?;
    let ops = &content.operations;
    let mut output = LayerContent::default();
    let mut changes = edit.words.iter().peekable();
    let mut index = 0;
    let mut start = 0;
    let mut hidden = false;
    for (pos, op) in ops.iter().enumerate() {
        match op.operator.as_str() {
            "BT" => hidden = false,
            "Tr" => hidden = matches!(op.operands.as_slice(), [Object::Integer(3)]),
            "Tz" if hidden && pos > 0 => {
                if let Some(change) = changes.next_if(|change| change.index == index) {
                    if pos - 1 < start {
                        return Err("Overlapping OCR words".into());
                    }
                    for item in &ops[start..pos - 1] {
                        output.push(item.clone())?;
                    }
                    start = replace_word(ops, pos, change, &mut output)?;
                    if changes.peek().is_none() {
                        break;
                    }
                }
                index += 1;
            }
            _ => {}
        }
    }
    if changes.peek().is_some() {
        return Err("OCR correction target is missing".into());
    }
    for item in &ops[start..] {
        output.push(item.clone())?;
    }
    let mut stream = Stream::new(
        Dictionary::new(),
        [EVB_OCR_LAYER_BEGIN, &output.bytes, EVB_OCR_LAYER_END].concat(),
    );
    stream.compress()?;
    let id = document.add_object(stream);
    let mut contents = document
        .resolved(document.dictionary(page)?.get(b"Contents")?)?
        .as_array()?
        .clone();
    contents[0] = Object::Reference(id);
    document
        .dictionary_mut(page)?
        .set("Contents", Object::Array(contents));
    Ok(())
}

// Each BMP word starts with Tf Tz. LTR has one show, RTL one per
// character, with font-size steps around the shows. Invert word_operations
// to reuse the exact frame, including the original skew and horizontal scale.
fn replace_word(
    ops: &[ContentOperation],
    pos: usize,
    change: &OcrWordCorrection,
    out: &mut LayerContent,
) -> Result<usize> {
    let select = &ops[pos - 1];
    let [Object::Name(font), size] = select.operands.as_slice() else {
        return Err("Missing OCR font".into());
    };
    if select.operator != "Tf"
        || !font.starts_with(b"EVBOcr_f")
        || change.after.is_empty()
        || change
            .after
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || ch.len_utf16() != 1)
    {
        return Err("Unsupported OCR word or font".into());
    }
    let size = object_to_f64(size)?;
    let scale = object_to_f64(ops[pos].operands.first().ok_or("Missing word scale")?)?;
    let mut cursor = pos + 1;
    let mut codes = Vec::new();
    let mut matrix = None;
    while let Some(op) = ops.get(cursor) {
        match op.operator.as_str() {
            "Tf" if ops
                .get(cursor + 1)
                .is_some_and(|next| next.operator == "Tm") => {}
            "Tm" => {
                if matrix.is_none() {
                    matrix = PdfMatrix::from_operation(op);
                }
            }
            "TJ" => {
                let array = op.operands.first().ok_or("Missing word")?.as_array()?;
                let [Object::String(bytes, _)] = array.as_slice() else {
                    return Err("Unsupported OCR text".into());
                };
                if !bytes.len().is_multiple_of(2) {
                    return Err("Invalid OCR encoding".into());
                }
                codes.extend(
                    bytes
                        .chunks_exact(2)
                        .map(|pair| u16::from_be_bytes([pair[0], pair[1]])),
                );
            }
            _ => break,
        }
        cursor += 1;
    }
    let m = matrix.ok_or("Missing OCR word placement")?;
    let text = String::from_utf16(&codes)?;
    if text.trim_end() != change.before || change.before.is_empty() {
        return Err("OCR text no longer matches this word".into());
    }
    let advance_scale = m.a.hypot(m.b);
    let mirrored = m.a * m.d - m.b * m.c < 0.0;
    if mirrored && ops.get(cursor).is_some_and(|op| op.operator == "Tf") {
        cursor += 1;
    }
    if advance_scale <= 0.0 || size <= 0.0 || scale <= 0.0 {
        return Err("Invalid OCR placement".into());
    }
    let sign = if mirrored { -1.0 } else { 1.0 };
    let along = (sign * m.a / advance_scale, sign * m.b / advance_scale);
    let length = change.before.encode_utf16().count() as f64
        * size
        * OCR_FONT_ADVANCE
        * scale
        * advance_scale
        / 100_000.0;
    let baseline = -OCR_FONT_DESCENT * size / 1000.0;
    let offset = if mirrored { length } else { 0.0 };
    let frame = layout::WordFrame {
        start: (
            m.e - offset * along.0 - baseline * m.c,
            m.f - offset * along.1 - baseline * m.d,
        ),
        along,
        up: (m.c, m.d),
        length,
        height: size * (OCR_FONT_ASCENT - OCR_FONT_DESCENT) / 1000.0,
        advance_scale,
    };
    let word = OcrStructuredWord {
        text: change.after.clone(),
        space_after: text.ends_with(' '),
        bbox: [0.0, 0.0, length, frame.height],
        direction: if mirrored {
            OcrTextDirection::Rtl
        } else {
            OcrTextDirection::Ltr
        },
    };
    layout::word_operations(
        &word,
        &frame,
        &OcrPageFonts {
            bmp: Some(font.clone()),
            companion: None,
        },
        out,
    )?;
    Ok(cursor)
}
