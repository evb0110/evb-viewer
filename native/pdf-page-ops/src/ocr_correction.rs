//! Change only word shows in the dedicated EVB invisible stream. A new
//! stream belongs to this page alone, even when two pages share contents.
use super::*;
use crate::split_pages::PdfMatrix;

pub(crate) fn target<T>(
    document: &impl PdfObjectSource,
    edit: &OcrCorrection,
    mut layer: impl FnMut(ObjectId) -> Result<Option<T>>,
) -> Result<(ObjectId, usize, T)> {
    let pages = PageLookup::new(document, document.located_pages())?;
    let page = pages.page_id(
        document,
        edit.page_index.checked_add(1).ok_or("Invalid OCR page")?,
    )?;
    let contents = document
        .resolved(document.dictionary(page)?.get(b"Contents")?)?
        .as_array()?;
    let mut found = None;
    for (slot, reference) in contents.iter().enumerate() {
        if let Some(value) = layer(reference.as_reference()?)? {
            // The reader joins all layers. A word index cannot pick one of them.
            if found.is_some() {
                return Err("Multiple dedicated EVB OCR layers".into());
            }
            found = Some((page, slot, value));
        }
    }
    found.ok_or_else(|| "Missing dedicated EVB OCR layer".into())
}

pub(crate) fn apply(document: &mut impl PdfObjectStore, edit: &OcrCorrection) -> Result<()> {
    let (page, slot, bytes) = target(document, edit, |id| {
        let stream = document.object(id)?.as_stream()?;
        Ok(
            plain_stream_with_limit(stream, MAX_OCR_CONTENT_STREAM_BYTES)
                .ok()
                .filter(|bytes| is_evb_ocr_layer_stream(bytes)),
        )
    })?;
    if edit.words.is_empty() {
        return Err("Expected OCR corrections".into());
    }
    let content = parse_complete_content_with_inline_images(&bytes)?.0?;
    let ops = &content.operations;
    let mut output = LayerContent::default();
    let mut changes = edit.words.iter().peekable();
    let mut index = 0;
    let mut start = 0;
    let mut hidden = false;
    let mut font_size = 1.0f64;
    let mut prev_word_unspaced = false;
    let mut operations = ops.iter().enumerate();
    while let Some((pos, op)) = operations.next() {
        match op.operator.as_str() {
            "BT" => {
                hidden = false;
                prev_word_unspaced = false;
            }
            "T*" | "'" | "\"" => prev_word_unspaced = false,
            "Tf" => {
                if let Some(size) = op
                    .operands
                    .get(1)
                    .and_then(|value| object_to_f64(value).ok())
                {
                    font_size = size.abs().max(f64::EPSILON);
                }
            }
            "Td" | "TD" => {
                if op
                    .operands
                    .get(1)
                    .and_then(|value| object_to_f64(value).ok())
                    .is_some_and(|y| y.abs() > font_size * 0.5)
                {
                    prev_word_unspaced = false;
                }
            }
            "Tr" => hidden = matches!(op.operands.as_slice(), [Object::Integer(3)]),
            "Tz" if hidden && pos > 0 => {
                if prev_word_unspaced {
                    return Err(
                        "OCR layer contains adjacent unspaced words that cannot be indexed safely"
                            .into(),
                    );
                }
                // A mirrored companion word has a Tz per letter, then an optional
                // space and a reset to its original Tf Tz. Keep the whole span intact.
                if let Some(actual) = ops.get(pos + 1).and_then(marked_word) {
                    let text = lopdf::decode_text_string(actual)?;
                    if !word_has_astral(&text)
                        || text
                            .chars()
                            .any(|ch| ch.is_whitespace() || ch == '\u{FEFF}')
                        || changes.peek().is_some_and(|change| change.index == index)
                    {
                        return Err("Unsupported OCR companion word".into());
                    }
                    operations.next();
                    let mut shows = 0;
                    let mut ended = false;
                    loop {
                        let (at, part) = operations.next().ok_or("Incomplete OCR word")?;
                        match part.operator.as_str() {
                            "Tf" if ended
                                && part.operands == ops[pos - 1].operands
                                && ops.get(at + 1).is_some_and(|scale| {
                                    scale.operator == "Tz" && scale.operands == op.operands
                                }) =>
                            {
                                operations.next();
                                break;
                            }
                            "EMC" if !ended && shows == text.chars().count() => {
                                ended = true;
                                shows = 0;
                            }
                            "TJ" => shows += 1,
                            "Tf" | "Tz" | "Tm" => {}
                            _ => return Err("Invalid OCR companion word".into()),
                        }
                    }
                    prev_word_unspaced = shows == 0;
                    index += 1;
                    continue;
                }
                let word = read_word(ops, pos)?;
                let trimmed = word.text.trim_end();
                if trimmed.is_empty()
                    || trimmed
                        .chars()
                        .any(|ch| ch.is_whitespace() || ch == '\u{FEFF}')
                {
                    return Err(
                        "OCR layer contains a multi-word token that cannot be corrected by word index"
                            .into(),
                    );
                }
                prev_word_unspaced = !word.text.ends_with(char::is_whitespace);
                if let Some(change) = changes.next_if(|change| change.index == index) {
                    if pos - 1 < start {
                        return Err("Overlapping OCR words".into());
                    }
                    for item in &ops[start..pos - 1] {
                        output.push(item.clone())?;
                    }
                    start = replace_word(&word, change, &mut output)?;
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
    contents[slot] = Object::Reference(id);
    document
        .dictionary_mut(page)?
        .set("Contents", Object::Array(contents));
    Ok(())
}

struct ParsedWord<'a> {
    font: &'a [u8],
    size: f64,
    scale: f64,
    matrix: PdfMatrix,
    text: String,
    cursor: usize,
}

fn read_word<'a>(ops: &'a [ContentOperation], pos: usize) -> Result<ParsedWord<'a>> {
    let select = &ops[pos - 1];
    let [Object::Name(font), size] = select.operands.as_slice() else {
        return Err("Missing OCR font".into());
    };
    if select.operator != "Tf" || !font.starts_with(b"EVBOcr_f") {
        return Err("Unsupported OCR word or font".into());
    }
    let size = object_to_f64(size)?;
    let scale = object_to_f64(ops[pos].operands.first().ok_or("Missing word scale")?)?;
    let mut cursor = pos + 1;
    let mut codes = Vec::new();
    let mut matrix: Option<PdfMatrix> = None;
    while let Some(op) = ops.get(cursor) {
        match op.operator.as_str() {
            "Tf" if ops
                .get(cursor + 1)
                .is_some_and(|next| next.operator == "Tm") => {}
            "Tm" => {
                // A mirrored word starts at its right edge, where a number
                // that comes first in the text does not stand.
                let next = PdfMatrix::from_operation(op);
                let along = |m: &PdfMatrix| m.a * m.e + m.b * m.f;
                if matrix.is_none()
                    || next
                        .as_ref()
                        .zip(matrix.as_ref())
                        .is_some_and(|(n, m)| n.a * n.d - n.b * n.c < 0.0 && along(n) < along(m))
                {
                    matrix = next;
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
    // A character-by-character word restores its starting font and size.
    // The next word can select the same font, but its Tf leads a Tz.
    if ops
        .get(cursor)
        .is_some_and(|op| op.operator == "Tf" && op.operands == select.operands)
        && ops.get(cursor + 1).is_none_or(|next| next.operator != "Tz")
    {
        cursor += 1;
    }
    let matrix = matrix.ok_or("Missing OCR word placement")?;
    let text = String::from_utf16(&codes)?;
    Ok(ParsedWord {
        font,
        size,
        scale,
        matrix,
        text,
        cursor,
    })
}

// Each BMP word starts with Tf Tz. RTL and Arabic-Indic numbers use one show per
// character, with font-size steps around the shows. Invert word_operations
// to reuse the exact frame, including the original skew and horizontal scale.
fn replace_word(
    parsed: &ParsedWord<'_>,
    change: &OcrWordCorrection,
    out: &mut LayerContent,
) -> Result<usize> {
    if change.after.is_empty()
        || change
            .after
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || ch.len_utf16() != 1)
    {
        return Err("Unsupported OCR word or font".into());
    }
    if parsed.text.trim_end() != change.before || change.before.is_empty() {
        return Err("OCR text no longer matches this word".into());
    }
    let m = parsed.matrix;
    let size = parsed.size;
    let scale = parsed.scale;
    let advance_scale = m.a.hypot(m.b);
    let mirrored = m.a * m.d - m.b * m.c < 0.0;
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
        space_after: parsed.text.ends_with(' '),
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
            bmp: Some(parsed.font.to_vec()),
            companion: None,
        },
        out,
    )?;
    Ok(parsed.cursor)
}
