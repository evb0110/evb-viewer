//! Render the displayed page in PDF coordinates. The slice has no annotation
//! appearances: the original page dictionary keeps its live annotations.
use super::*;
use evb_pdf_image_combine::{
    write_pdf, FramePolicy, ImageCompression, ImageProcessing, ImageSpec, InputSource, PageSpec,
    PdfBuildOptions, PdfPageSize,
};
use evb_pdf_reader::pdf_source::viewer::{
    appearances::ReaderSliceOptions, slice::read_selected_page_slice,
};
use evb_pdf_tile::{SinglePageSlice, TileBackground, MAX_PDF_BYTES};

const MAX_PIXELS: u64 = 80_000_000;
const MAX_DIMENSION: u32 = 40_000;
const TILE: u32 = 1024;

fn render(
    session: &mut ViewerSourceSession<&[u8]>,
    number: u32,
    geometry: PageGeometry,
    dpi: u32,
    gray: bool,
) -> Result<Option<(Vec<u8>, PdfPageSize)>> {
    let view = geometry.crop_box.unwrap_or(geometry.media_box);
    let scale = geometry.user_unit * f64::from(dpi) / 72.;
    let (mut w, mut h) = (
        (view.width() * scale).ceil() as u32,
        (view.height() * scale).ceil() as u32,
    );
    if matches!(geometry.rotation, 90 | 270) {
        std::mem::swap(&mut w, &mut h);
    }
    let pixels = u64::from(w) * u64::from(h);
    if pixels == 0 || pixels > MAX_PIXELS || w.max(h) > MAX_DIMENSION {
        return Ok(None);
    }
    let mut matrix = match geometry.rotation {
        90 => [0., scale, scale, 0., -view.y1 * scale, -view.x1 * scale],
        180 => [-scale, 0., 0., scale, view.x2 * scale, -view.y1 * scale],
        270 => [0., -scale, -scale, 0., view.y2 * scale, view.x2 * scale],
        _ => [scale, 0., 0., -scale, -view.x1 * scale, view.y2 * scale],
    };
    let slice = read_selected_page_slice(
        &session.source,
        session.len,
        &mut session.indexes,
        number,
        MAX_PDF_BYTES,
        0,
        &ReaderSliceOptions::default(),
    )?;
    let mut page = SinglePageSlice::open(slice)?;
    let magic = if gray { "P5" } else { "P6" };
    let channels = if gray { 1 } else { 3 };
    let mut image = format!("{magic}\n{w} {h}\n255\n").into_bytes();
    let start = image.len();
    image.resize(start + pixels as usize * channels, 0);
    let [_, _, _, _, tx, ty] = matrix;
    for y in (0..h).step_by(TILE as usize) {
        let height = TILE.min(h - y);
        matrix[5] = ty - f64::from(y);
        for x in (0..w).step_by(TILE as usize) {
            let width = TILE.min(w - x);
            matrix[4] = tx - f64::from(x);
            let rgba = page.render_tile(width, height, TileBackground::OpaqueWhite, matrix)?;
            for (i, row) in rgba.chunks_exact(width as usize * 4).enumerate() {
                let offset = start + ((y as usize + i) * w as usize + x as usize) * channels;
                for (pixel, src) in image[offset..]
                    .chunks_exact_mut(channels)
                    .zip(row.chunks_exact(4))
                {
                    if gray {
                        pixel[0] = ((299 * u32::from(src[0])
                            + 587 * u32::from(src[1])
                            + 114 * u32::from(src[2])
                            + 500)
                            / 1000) as u8;
                    } else {
                        pixel.copy_from_slice(&src[..3]);
                    }
                }
            }
        }
    }
    Ok(Some((
        image,
        PdfPageSize {
            width_points: f64::from(w) * 72. / f64::from(dpi),
            height_points: f64::from(h) * 72. / f64::from(dpi),
        },
    )))
}

fn encode(image: &[u8], size: PdfPageSize, settings: &Settings, workers: usize) -> Result<Vec<u8>> {
    let bw = settings.color_mode == OptimizeColor::BlackAndWhite;
    let page = PageSpec::Image {
        page_size: Some(size),
        placement: None,
        rotation_degrees: 0,
        frames: FramePolicy::ExactlyOne,
        image: ImageSpec {
            source: InputSource::Bytes {
                file_name: if settings.color_mode == OptimizeColor::Original {
                    "page.ppm"
                } else {
                    "page.pgm"
                },
                data: image,
            },
            compression: if bw {
                ImageCompression::Auto
            } else {
                ImageCompression::JpegWithFlateFallback {
                    quality: settings.jpeg_quality,
                }
            },
            processing: if bw {
                ImageProcessing::BlackAndWhite
            } else {
                ImageProcessing::None
            },
            size_guardrail: None,
        },
    };
    write_pdf(
        Vec::new(),
        [page],
        &PdfBuildOptions {
            max_pixels: MAX_PIXELS,
            max_output_bytes: MAX_PDF_BYTES as u64,
            allow_large_output: true,
            worker_threads: workers,
            ..Default::default()
        },
        |_| {},
    )
}

pub(super) fn replace(
    host: &impl Host,
    input: &[u8],
    settings: &Settings,
    count: u32,
) -> Result<(Vec<u8>, Vec<u32>)> {
    let len = input.len() as u64;
    let mut pdf = SourcePdf::open_append_base(input, len)?;
    let mut base = pdf.take_append_base()?;
    let resolver = PageTreeResolver::new(&base.previous_document)?;
    let structural = Some(&pdf as StructuralSource);
    let mut session = None;
    let mut pages = Vec::new();
    let total = count * 2 + 4;
    for number in 1..=count {
        host.progress((number - 1) * 2, total)?;
        let name = format!("page-{number}.pdf");
        let ready = if let Some(bytes) = host.scratch(&name)? {
            !bytes.is_empty()
        } else {
            let id = resolver.page_id(&base.previous_document, number)?;
            let info = inspect_source_page_for_replacement(&mut base, structural, id, false, true)?;
            let dpi = if info.outcome.is_none() {
                let (source, direct) =
                    painted_image_facts(&base, structural, number, id, &info.painted)?;
                settings.dpi(source, direct)
            } else {
                None
            };
            let rendered = if let Some(dpi) = dpi {
                let geometry = get_page_geometry(&base.previous_document, number)?;
                let viewer = match &mut session {
                    Some(viewer) => viewer,
                    None => session.insert(ViewerSourceSession::request(input, len)?),
                };
                // Unsupported or over-budget slices retain their source content.
                render(
                    viewer,
                    number,
                    geometry,
                    dpi,
                    settings.color_mode != OptimizeColor::Original,
                )
                .ok()
                .flatten()
            } else {
                None
            };
            host.progress(2 * number - 1, total)?;
            let encoded = match rendered {
                Some((image, size)) => encode(&image, size, settings, host.workers())?,
                None => Vec::new(),
            };
            host.checkpoint(&name, &encoded)?;
            !encoded.is_empty()
        };
        if ready {
            pages.push(ReplacePageImagesPage {
                page_number: number,
                replacement: name,
                replacement_page_number: 1,
            });
        }
    }
    drop(session);
    host.progress(count * 2, total)?;
    if pages.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let report = replace_page_images_in(
        &mut base,
        structural,
        &ReplacePageImagesFile {
            pages,
            max_byte_ratio: LOSSY_RATIO,
        },
        |name| {
            host.progress(count * 2, total)?;
            load_pdf_bytes(&host.scratch(name)?.ok_or("Missing optimized page")?)
        },
    )?;
    let tail = if report.changed {
        appended_revision_bytes(&mut base)?
    } else {
        Vec::new()
    };
    Ok((tail, report.changed_pages))
}
