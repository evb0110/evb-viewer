//! FreeText print synthesis, independent of editor admission.

use super::*;
use crate::annotations::{line_origin, TextAlignment, TextSizePolicy};
use crate::free_text_frame::{colour, default_appearance, entry, free_text_frame, FreeTextFrame};
use crate::text_box_font::{
    layout_simple, layout_with_fonts, Geometry, Line, SharedFonts, FONTS, LINE_HEIGHT, PADDING_X,
};

/// The fonts of one print job: the bundled faces, then each document program
/// a label draws with, decoded once. Each is embedded once, after the last
/// label, as one subset with the glyphs every label draws with it.
#[derive(Default)]
pub(crate) struct PrintFonts {
    programs: Vec<(ObjectId, Vec<u8>)>,
    subsets: SharedFonts,
    pub(super) widgets: WidgetJob,
}

impl PrintFonts {
    fn program(&self, index: usize) -> &[u8] {
        FONTS
            .get(index)
            .copied()
            .unwrap_or_else(|| &self.programs[index - FONTS.len()].1)
    }

    pub(crate) fn embed(self, document: &mut Document) -> Result<()> {
        let Self {
            programs, subsets, ..
        } = self;
        let programs = programs.iter().map(|(_, program)| program.as_slice());
        subsets.embed(
            document,
            &FONTS.into_iter().chain(programs).collect::<Vec<_>>(),
        )
    }
}

pub(super) struct PrintTextBody<'a> {
    pub(super) text: &'a str,
    pub(super) font_name: &'a [u8],
    pub(super) color: &'a [f64],
    pub(super) size_policy: TextSizePolicy,
    pub(super) alignment: TextAlignment,
    pub(super) geometry: Geometry,
    pub(super) font_resources: &'a [Dictionary],
    pub(super) flow: PrintTextFlow,
}

pub(super) enum PrintTextFlow {
    Wrap,
    Single,
    Combo,
    List {
        top: Option<usize>,
        selected: Vec<usize>,
    },
}

impl PrintTextBody<'_> {
    fn layout(
        &mut self,
        programs: &[&[u8]],
        lay_out: impl Fn(f64, f64) -> Vec<Line>,
        content: &mut String,
    ) -> (f64, Vec<Line>) {
        let geometry = &mut self.geometry;
        if matches!(self.flow, PrintTextFlow::Single | PrintTextFlow::Wrap) {
            return crate::annotations::fit_text_box(
                self.size_policy,
                geometry,
                programs,
                |width, size| {
                    lay_out(
                        if matches!(self.flow, PrintTextFlow::Single) {
                            f64::INFINITY
                        } else {
                            width
                        },
                        size,
                    )
                },
                self.alignment,
            );
        }

        // A choice row never wraps or shrinks a fixed font to the available
        // width. Measure autosized labels once, including the horizontal inset.
        let unwrapped = |size| lay_out(f64::INFINITY, size);
        let size = match self.size_policy {
            TextSizePolicy::Fixed(size) => size,
            TextSizePolicy::Auto => {
                let rows = unwrapped(1.0);
                let widest = rows.iter().map(|row| row.width).fold(0.0, f64::max);
                let height = geometry.height / (rows.len().max(1) as f64 * LINE_HEIGHT);
                let width = geometry.width / (widest + 2.0 * PADDING_X);
                let min = (geometry.height / LINE_HEIGHT).clamp(0.5, 4.0);
                ((height.min(width) * 100.0).floor() / 100.0).clamp(min, 72.0)
            }
        };
        let lines = unwrapped(size);
        let row_height = LINE_HEIGHT * size;
        let PrintTextFlow::List { top, selected } = &self.flow else {
            // Centre a single selected label along the widget's local y axis.
            let offset = ((geometry.height - row_height) / 2.0).max(0.0);
            geometry.matrix[4] += geometry.matrix[2] * offset;
            geometry.matrix[5] += geometry.matrix[3] * offset;
            geometry.height = geometry.height.min(row_height);
            return (size, lines);
        };
        let visible = ((geometry.height / row_height).floor() as usize).min(lines.len());
        let first = top.unwrap_or_else(|| match (selected.first(), selected.last()) {
            (Some(&lo), Some(&hi)) => (hi + 1).saturating_sub(visible).min(lo),
            _ => 0,
        });
        // Clip both highlights and glyphs to the same rectangle. Include a
        // partially visible final row, even when no whole row fits.
        let lines: Vec<_> = lines.into_iter().skip(first).take(visible + 1).collect();
        if !selected.is_empty() {
            content.push_str(&format!(
                "q {} cm 0 0 {} {} re W n 0.600006 0.756866 0.854904 rg\n",
                format_operands(&geometry.matrix),
                number_to_content(geometry.width),
                number_to_content(geometry.height),
            ));
            for &index in selected {
                if (first..first + lines.len()).contains(&index) {
                    let bottom = geometry.height - (index - first + 1) as f64 * row_height;
                    content.push_str(&format!(
                        "0 {} re f\n",
                        format_operands(&[bottom, geometry.width, row_height])
                    ));
                }
            }
            content.push_str("Q\n");
        }
        (size, lines)
    }
}

/// Lays out and appends a fitted text body (`BT ... ET`) into `content`,
/// populating `resources` with the chosen document or subsetted font.
pub(super) fn append_laid_out_text_body(
    document: &mut Document,
    mut body: PrintTextBody<'_>,
    job: &mut PrintFonts,
    resources: &mut Dictionary,
    content: &mut String,
) -> bool {
    let color = colour(body.color, true);
    let text = body.text;
    if let Some((font, simple_font)) = body.font_resources.iter().find_map(|fonts| {
        let font = fonts.get(body.font_name).ok()?;
        crate::text_box_font::simple_font_metrics(document, font, body.text)
            .map(|simple_font| (font.clone(), simple_font))
    }) {
        resources.set("Font", Dictionary::from_iter([("PrintText", font)]));
        let (size, lines) = body.layout(
            &[],
            |width, size| layout_simple(text, width, size, &simple_font),
            content,
        );
        content.push_str(&format!(
            "q {} cm 0 0 {} {} re W n BT {color} /PrintText {} Tf\n",
            format_operands(&body.geometry.matrix),
            number_to_content(body.geometry.width),
            number_to_content(body.geometry.height),
            number_to_content(size),
        ));
        for (index, line) in lines.iter().enumerate() {
            let (left, baseline) = line_origin(&body.geometry, line, index, size, body.alignment);
            let encoded = simple_font
                .encoding
                .encode_str(&line.text)
                .unwrap_or_default();
            let hex: String = encoded.iter().map(|byte| format!("{byte:02X}")).collect();
            content.push_str(&format!(
                "1 0 0 1 {} {} Tm <{hex}> Tj\n",
                number_to_content(left),
                number_to_content(baseline),
            ));
        }
        content.push_str("ET Q\n");
        true
    } else {
        // The job's indexes of this label's programs: complete document
        // programs precede the portable script fonts.
        let mut order = Vec::new();
        for fonts in body.font_resources {
            for (_, font) in fonts
                .iter()
                .filter(|(name, _)| name.as_slice() == body.font_name)
                .chain(
                    fonts
                        .iter()
                        .filter(|(name, _)| name.as_slice() != body.font_name),
                )
            {
                let Some(id) = font_program_id(document, font) else {
                    continue;
                };
                let known = job.programs.iter().position(|(known, _)| *known == id);
                let index = known.or_else(|| {
                    job.programs
                        .push((id, print_font_program(document, id).ok()?));
                    Some(job.programs.len() - 1)
                });
                let index = index.map(|index| FONTS.len() + index);
                order.extend(index.filter(|index| !order.contains(index)));
            }
        }
        order.extend(0..FONTS.len());
        let programs: Vec<&[u8]> = order.iter().map(|index| job.program(*index)).collect();
        let (size, mut lines) = body.layout(
            &programs,
            |width, size| layout_with_fonts(text, width, size, &programs, None),
            content,
        );
        let covered = lines
            .iter()
            .all(|line| !line.substituted && line.glyphs.iter().all(|glyph| glyph.id != 0));
        for glyph in lines.iter_mut().flat_map(|line| &mut line.glyphs) {
            glyph.font = order[glyph.font];
        }
        resources.set("Font", job.subsets.resources(document, &lines));
        content.push_str(&crate::annotations::text_box_content(
            &body.geometry,
            &color,
            &lines,
            size,
            body.alignment,
        ));
        covered
    }
}

pub(super) enum FreeTextAppearance {
    Synthesized {
        appearance: ObjectId,
        print_rect: Option<PdfRect>,
    },
    NoDraw,
}

/// Synthesize foreign FreeText in PDF space.
///
/// When `allow_empty_text_frame` is false (Auto mode), requires nonblank text
/// before allocating any font or appearance objects; otherwise returns `NoDraw`.
/// When `allow_empty_text_frame` is true (Composed print), a visible frame or
/// callout is still synthesized even when text is empty.
pub(super) fn missing_free_text_appearance(
    document: &mut Document,
    annotation: &Dictionary,
    page_id: ObjectId,
    job: &mut PrintFonts,
    allow_empty_text_frame: bool,
) -> Result<FreeTextAppearance> {
    let rect =
        read_annotation_rect(document, annotation).ok_or("Invalid FreeText print rectangle")?;
    let text =
        crate::rich_text::resolve_free_text_print_text(document, annotation).unwrap_or_default();
    let has_text = !text.trim().is_empty();
    let mut frame = free_text_frame(document, annotation, rect);
    let has_visible_frame = !frame.content.is_empty() || !frame.callout_content.is_empty();
    if !has_text && (!allow_empty_text_frame || !has_visible_frame) {
        return Ok(FreeTextAppearance::NoDraw);
    }
    let bbox = frame.print_bounds(rect);
    let mut content = std::mem::take(&mut frame.content);
    content.push_str(&std::mem::take(&mut frame.callout_content));
    let mut resources = Dictionary::new();
    if has_text {
        let da = default_appearance(document, annotation).unwrap_or_default();
        let size_policy = if da.is_autosize() {
            TextSizePolicy::Auto
        } else {
            TextSizePolicy::Fixed(da.font_size().unwrap_or(12.0))
        };
        let alignment = TextAlignment::from_pdf_quadding(
            entry(document, annotation, b"Q").and_then(|v| v.as_i64().ok()),
        );
        let font_name = da.font.unwrap_or_else(|| b"Helv".to_vec());
        let color = da.fill.unwrap_or_else(|| vec![0.0]);
        let page_rotation = resolve_page_rotation(document, page_id)?;
        let geometry = print_text_geometry(document, annotation, rect, page_rotation)
            .map(|geometry| FreeTextFrame::fit(Some(&frame), geometry));
        match geometry {
            Ok(geometry) => {
                let font_resources = free_text_fonts(document, annotation, page_id)?;
                append_laid_out_text_body(
                    document,
                    PrintTextBody {
                        text: &text,
                        font_name: &font_name,
                        color: &color,
                        size_policy,
                        alignment,
                        geometry,
                        font_resources: &font_resources,
                        flow: PrintTextFlow::Wrap,
                    },
                    job,
                    &mut resources,
                    &mut content,
                );
            }
            Err(error) if !has_visible_frame => return Err(error),
            Err(_) => {}
        }
    }
    let form = lopdf::dictionary! {
        "Type" => "XObject",
        "Subtype" => "Form",
        "BBox" => rect_object(bbox),
        "Resources" => resources
    };
    let print_rect =
        (bbox.x1 != rect.x1 || bbox.y1 != rect.y1 || bbox.x2 != rect.x2 || bbox.y2 != rect.y2)
            .then_some(bbox);
    Ok(FreeTextAppearance::Synthesized {
        appearance: document.add_object(Stream::new(form, content.into_bytes())),
        print_rect,
    })
}

/// A document's TrueType program, when print can lay text out with it.
fn print_font_program(document: &Document, id: ObjectId) -> Result<Vec<u8>> {
    use skrifa::{raw::TableProvider, MetadataProvider};
    let stream = document.get_object(id)?.as_stream()?;
    let bytes = crate::decompressed_stream_with_limit(stream, FONT_PROGRAM_BYTES)?;
    let face = skrifa::FontRef::from_index(&bytes, 0)?;
    let metrics = face.metrics(
        skrifa::instance::Size::unscaled(),
        skrifa::instance::LocationRef::default(),
    );
    if face.glyf().is_err() || metrics.bounds.is_none() || metrics.units_per_em == 0 {
        return Err("Unusable print font program".into());
    }
    Ok(bytes)
}

fn print_text_geometry(
    document: &Document,
    annotation: &Dictionary,
    rect: PdfRect,
    page_rotation: i64,
) -> Result<crate::text_box_font::Geometry> {
    let rotation = annotation
        .get(b"Rotate")
        .ok()
        .and_then(|v| document.dereference(v).ok()?.1.as_i64().ok())
        .unwrap_or(0)
        .rem_euclid(360);
    if crate::text_box_font::editor_geometry(annotation).is_some() {
        let visible =
            read_box(document, annotation, b"Rect")?.ok_or("Invalid FreeText rectangle")?;
        let (source, rotation) = crate::text_box_font::stored_editor_geometry(
            document,
            annotation,
            visible,
            rotation,
            page_rotation,
        )?;
        crate::text_box_font::geometry(source, rotation, page_rotation)
    } else {
        // Foreign /Rect is already in PDF space. Own rotation turns the text
        // counterclockwise within that rectangle; page /Rotate is applied when
        // placing the page, not while laying out its annotation.
        crate::text_box_font::geometry(rect, 0, rotation)
    }
}
