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
use evb_pdf_tile::{ImageBudget, SinglePageSlice, TileBackground, MAX_PDF_BYTES};

const MAX_PIXELS: u64 = 80_000_000;
const MAX_DIMENSION: u32 = 40_000;
/// The replaced pages as revisions that follow the source. Only one piece is in memory.
pub(super) const TAIL: &str = "opt-raster-tail";
const TAIL_PIECE_BYTES: u64 = if cfg!(test) { 1 } else { 64 << 20 };

struct RenderPlan {
    w: u32,
    h: u32,
    matrix: [f64; 6],
    dpi: u32,
}

fn plan_render(geometry: PageGeometry, dpi: u32) -> Option<RenderPlan> {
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
        return None;
    }
    let matrix = match geometry.rotation {
        90 => [0., scale, scale, 0., -view.y1 * scale, -view.x1 * scale],
        180 => [-scale, 0., 0., scale, view.x2 * scale, -view.y1 * scale],
        270 => [0., -scale, -scale, 0., view.y2 * scale, view.x2 * scale],
        _ => [scale, 0., 0., -scale, -view.x1 * scale, view.y2 * scale],
    };
    Some(RenderPlan { w, h, matrix, dpi })
}

fn render_slice(
    slice: Vec<u8>,
    plan: RenderPlan,
    gray: bool,
    picture: usize,
) -> Result<(Vec<u8>, PdfPageSize)> {
    let RenderPlan { w, h, matrix, dpi } = plan;
    let pixels = u64::from(w) * u64::from(h);
    let mut page = SinglePageSlice::open_with_image_budget(slice, ImageBudget::for_job(picture))?;
    let magic = if gray { "P5" } else { "P6" };
    let channels = if gray { 1 } else { 3 };
    let mut image = format!("{magic}\n{w} {h}\n255\n").into_bytes();
    let start = image.len();
    image.resize(start + pixels as usize * channels, 0);
    let mut target = image[start..].chunks_exact_mut(channels);
    page.render_rows(w, h, TileBackground::OpaqueWhite, matrix, |rows| {
        let pixels = target.by_ref().zip(rows.chunks_exact(4));
        if gray {
            for (pixel, src) in pixels {
                pixel[0] = ((299 * u32::from(src[0])
                    + 587 * u32::from(src[1])
                    + 114 * u32::from(src[2])
                    + 500)
                    / 1000) as u8;
            }
        } else {
            for (pixel, src) in pixels {
                pixel.copy_from_slice(&src[..3]);
            }
        }
        Ok::<_, NativeError>(())
    })?;
    Ok((
        image,
        PdfPageSize {
            width_points: f64::from(w) * 72. / f64::from(dpi),
            height_points: f64::from(h) * 72. / f64::from(dpi),
        },
    ))
}

fn render_and_encode_slice(
    slice: Vec<u8>,
    plan: RenderPlan,
    picture: usize,
    settings: &Settings,
    workers: usize,
) -> std::result::Result<Vec<u8>, String> {
    let gray = settings.color_mode != OptimizeColor::Original;
    let Ok((image, size)) = render_slice(slice, plan, gray, picture) else {
        // Unsupported or over-budget slices retain their source content.
        return Ok(Vec::new());
    };
    encode(&image, size, settings, workers).map_err(|e| e.to_string())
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
    source: &impl ByteSource,
    len: u64,
    settings: &Settings,
    count: u32,
) -> Result<(u64, Vec<u32>)> {
    use evb_native_support::batch::{
        decoded_batch_budget, run_ordered_batch, BatchOutput, BatchStep,
    };
    use std::cell::Cell;

    let mut pdf = SourcePdf::open_append_base(RangeCacheSource::new(source), len)?;
    let mut base = pdf.take_append_base()?;
    let resolver = PageTreeResolver::new(&base.previous_document)?;
    let structural = Some(&pdf as StructuralSource);
    let mut session = None;
    let mut pages = Vec::new();
    let total = count * 2 + 4;
    let channels = if settings.color_mode != OptimizeColor::Original {
        1u64
    } else {
        3u64
    };
    let completed_progress = Cell::new(0u32);
    let picture = host.picture_bytes();
    let max_slice = ImageBudget::for_job(picture).slice_bytes();
    let host_workers = host.workers();

    enum RasterReady {
        Cached {
            number: u32,
            name: String,
            bytes: u64,
        },
        Empty {
            number: u32,
            name: String,
        },
    }

    run_ordered_batch(
        1..=count,
        host_workers,
        decoded_batch_budget(host.memory_mb()),
        |number| {
            host.progress(completed_progress.get(), total)?;
            let name = format!("page-{number}.pdf");
            if let Some(bytes) = host.scratch_len(&name)? {
                return Ok(BatchStep::Ready(RasterReady::Cached {
                    number,
                    name,
                    bytes,
                }));
            }
            let id = resolver.page_id(&base.previous_document, number)?;
            let info = inspect_source_page_for_replacement(&mut base, structural, id, false, true)?;
            let dpi = if info.outcome.is_none() {
                let (source, direct) =
                    painted_image_facts(&base, structural, number, id, &info.painted)?;
                settings.dpi(source, direct)
            } else {
                None
            };
            let job = if let Some(dpi) = dpi {
                let geometry = get_page_geometry(&base.previous_document, number)?;
                if let Some(plan) = plan_render(geometry, dpi) {
                    let viewer = match &mut session {
                        Some(viewer) => viewer,
                        None => session.insert(ViewerSourceSession::request(source, len)?),
                    };
                    read_selected_page_slice(
                        &viewer.source,
                        viewer.len,
                        &mut viewer.indexes,
                        number,
                        max_slice,
                        0,
                        &ReaderSliceOptions::default(),
                    )
                    .ok()
                    .filter(|slice| slice.complete)
                    .map(|slice| (slice.bytes, plan))
                } else {
                    None
                }
            } else {
                None
            };
            match job {
                Some((slice, plan)) => {
                    let weight = u64::from(plan.w)
                        .saturating_mul(u64::from(plan.h))
                        .saturating_mul(channels)
                        .saturating_add(slice.len() as u64);
                    Ok(BatchStep::Work {
                        input: (number, name, slice, plan),
                        weight,
                    })
                }
                None => Ok(BatchStep::Ready(RasterReady::Empty { number, name })),
            }
        },
        |(number, name, slice, plan), in_parallel| {
            let inner_workers = if in_parallel { 1 } else { host_workers };
            let encoded = render_and_encode_slice(slice, plan, picture, settings, inner_workers)?;
            Ok::<_, String>((number, name, encoded))
        },
        |out| -> Result<()> {
            match out {
                BatchOutput::Ready(RasterReady::Cached {
                    number,
                    name,
                    bytes,
                }) => {
                    let next = completed_progress.get().max(2 * number);
                    completed_progress.set(next);
                    host.progress(next, total)?;
                    if bytes != 0 {
                        pages.push((number, name, bytes));
                    }
                }
                BatchOutput::Ready(RasterReady::Empty { number, name }) => {
                    let mid = completed_progress.get().max(2 * number - 1);
                    completed_progress.set(mid);
                    host.progress(mid, total)?;
                    host.checkpoint(&name, &[])?;
                    let next = mid.max(2 * number);
                    completed_progress.set(next);
                    host.progress(next, total)?;
                }
                BatchOutput::Worked((number, name, encoded)) => {
                    let mid = completed_progress.get().max(2 * number - 1);
                    completed_progress.set(mid);
                    host.progress(mid, total)?;
                    host.checkpoint(&name, &encoded)?;
                    let next = mid.max(2 * number);
                    completed_progress.set(next);
                    host.progress(next, total)?;
                    if !encoded.is_empty() {
                        pages.push((number, name, encoded.len() as u64));
                    }
                }
            }
            Ok(())
        },
    )?;
    drop(session);
    host.progress(count * 2, total)?;
    let mut tail = host.create(TAIL)?;
    let mut tail_len = 0;
    let mut replaced = Vec::new();
    let mut pages = pages.into_iter().peekable();
    while pages.peek().is_some() {
        let mut room = TAIL_PIECE_BYTES;
        let mut piece = Vec::new();
        while let Some((number, name, bytes)) =
            pages.next_if(|page| piece.is_empty() || page.2 <= room)
        {
            room = room.saturating_sub(bytes);
            piece.push(ReplacePageImagesPage {
                page_number: number,
                replacement: name,
                replacement_page_number: 1,
            });
        }
        let report = replace_page_images_in(
            &mut base,
            structural,
            &ReplacePageImagesFile {
                pages: piece,
                max_byte_ratio: LOSSY_RATIO,
            },
            |name| {
                host.progress(count * 2, total)?;
                load_pdf_bytes(&host.scratch(name)?.ok_or("Missing optimized page")?)
            },
        )?;
        if report.changed {
            let revision = appended_revision_bytes(&mut base)?;
            tail.write_all(&revision)?;
            base.advance_verified_revision_bytes(&revision)?;
            tail_len += revision.len() as u64;
            replaced.extend(report.changed_pages);
        }
    }
    tail.flush()?;
    Ok((tail_len, replaced))
}
