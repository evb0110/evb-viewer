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

fn render_slice(slice: Vec<u8>, plan: RenderPlan, gray: bool) -> Result<(Vec<u8>, PdfPageSize)> {
    let RenderPlan {
        w,
        h,
        mut matrix,
        dpi,
    } = plan;
    let pixels = u64::from(w) * u64::from(h);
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
            if gray {
                for (i, row) in rgba.chunks_exact(width as usize * 4).enumerate() {
                    let offset = start + (y as usize + i) * w as usize + x as usize;
                    for (pixel, src) in image[offset..offset + width as usize]
                        .iter_mut()
                        .zip(row.chunks_exact(4))
                    {
                        *pixel = ((299 * u32::from(src[0])
                            + 587 * u32::from(src[1])
                            + 114 * u32::from(src[2])
                            + 500)
                            / 1000) as u8;
                    }
                }
            } else {
                for (i, row) in rgba.chunks_exact(width as usize * 4).enumerate() {
                    let offset = start + ((y as usize + i) * w as usize + x as usize) * 3;
                    for (pixel, src) in image[offset..offset + width as usize * 3]
                        .chunks_exact_mut(3)
                        .zip(row.chunks_exact(4))
                    {
                        pixel.copy_from_slice(&src[..3]);
                    }
                }
            }
        }
    }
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
    settings: &Settings,
    workers: usize,
) -> std::result::Result<Vec<u8>, String> {
    let gray = settings.color_mode != OptimizeColor::Original;
    let Ok((image, size)) = render_slice(slice, plan, gray) else {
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

    #[cfg(not(target_family = "wasm"))]
    let parallel_batch_limit = if count > 1 && host.workers() > 1 {
        host.workers().min(8)
    } else {
        1
    };

    #[cfg(not(target_family = "wasm"))]
    if parallel_batch_limit > 1 {
        use rayon::prelude::*;

        const RASTER_SLICE_BATCH_BYTES: usize = 32 * 1024 * 1024;
        struct PendingRaster {
            number: u32,
            name: String,
            job: Option<(Vec<u8>, RenderPlan)>,
        }

        let mut pending: Vec<PendingRaster> = Vec::with_capacity(parallel_batch_limit);
        let mut batch_slice_bytes = 0usize;
        let mut completed_progress = 0u32;
        let flush_pending = |pending: &mut Vec<PendingRaster>,
                             pages: &mut Vec<ReplacePageImagesPage<String>>,
                             completed_progress: &mut u32|
         -> Result<()> {
            if pending.is_empty() {
                return Ok(());
            }
            let encoded_batch: Vec<(u32, String, std::result::Result<Vec<u8>, String>)> =
                if pending.len() == 1 {
                    pending
                        .drain(..)
                        .map(|item| {
                            let res = match item.job {
                                Some((slice, plan)) => {
                                    render_and_encode_slice(slice, plan, settings, host.workers())
                                }
                                None => Ok(Vec::new()),
                            };
                            (item.number, item.name, res)
                        })
                        .collect()
                } else {
                    std::mem::take(pending)
                        .into_par_iter()
                        .map(|item| {
                            let res = match item.job {
                                Some((slice, plan)) => {
                                    render_and_encode_slice(slice, plan, settings, 1)
                                }
                                None => Ok(Vec::new()),
                            };
                            (item.number, item.name, res)
                        })
                        .collect()
                };
            for (number, name, encoded_res) in encoded_batch {
                *completed_progress = (*completed_progress).max(2 * number - 1);
                host.progress(*completed_progress, total)?;
                let encoded = encoded_res.map_err(Box::<dyn std::error::Error>::from)?;
                host.checkpoint(&name, &encoded)?;
                *completed_progress = (*completed_progress).max(2 * number);
                host.progress(*completed_progress, total)?;
                if !encoded.is_empty() {
                    pages.push(ReplacePageImagesPage {
                        page_number: number,
                        replacement: name,
                        replacement_page_number: 1,
                    });
                }
            }
            Ok(())
        };

        for number in 1..=count {
            host.progress(completed_progress, total)?;
            let name = format!("page-{number}.pdf");
            if let Some(bytes) = host.scratch(&name)? {
                flush_pending(&mut pending, &mut pages, &mut completed_progress)?;
                batch_slice_bytes = 0;
                completed_progress = completed_progress.max(2 * number);
                host.progress(completed_progress, total)?;
                if !bytes.is_empty() {
                    pages.push(ReplacePageImagesPage {
                        page_number: number,
                        replacement: name,
                        replacement_page_number: 1,
                    });
                }
                continue;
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
                        None => session.insert(ViewerSourceSession::request(input, len)?),
                    };
                    read_selected_page_slice(
                        &viewer.source,
                        viewer.len,
                        &mut viewer.indexes,
                        number,
                        MAX_PDF_BYTES,
                        0,
                        &ReaderSliceOptions::default(),
                    )
                    .ok()
                    .map(|slice| (slice, plan))
                } else {
                    None
                }
            } else {
                None
            };
            if let Some((ref slice, _)) = job {
                batch_slice_bytes = batch_slice_bytes.saturating_add(slice.len());
            }
            pending.push(PendingRaster { number, name, job });
            if pending.len() >= parallel_batch_limit
                || batch_slice_bytes >= RASTER_SLICE_BATCH_BYTES
            {
                flush_pending(&mut pending, &mut pages, &mut completed_progress)?;
                batch_slice_bytes = 0;
            }
        }
        flush_pending(&mut pending, &mut pages, &mut completed_progress)?;
    } else {
        for number in 1..=count {
            host.progress((number - 1) * 2, total)?;
            let name = format!("page-{number}.pdf");
            let ready = if let Some(bytes) = host.scratch(&name)? {
                !bytes.is_empty()
            } else {
                let id = resolver.page_id(&base.previous_document, number)?;
                let info =
                    inspect_source_page_for_replacement(&mut base, structural, id, false, true)?;
                let dpi = if info.outcome.is_none() {
                    let (source, direct) =
                        painted_image_facts(&base, structural, number, id, &info.painted)?;
                    settings.dpi(source, direct)
                } else {
                    None
                };
                let encoded = if let Some(dpi) = dpi {
                    let geometry = get_page_geometry(&base.previous_document, number)?;
                    if let Some(plan) = plan_render(geometry, dpi) {
                        let viewer = match &mut session {
                            Some(viewer) => viewer,
                            None => session.insert(ViewerSourceSession::request(input, len)?),
                        };
                        let slice = read_selected_page_slice(
                            &viewer.source,
                            viewer.len,
                            &mut viewer.indexes,
                            number,
                            MAX_PDF_BYTES,
                            0,
                            &ReaderSliceOptions::default(),
                        )
                        .ok();
                        host.progress(2 * number - 1, total)?;
                        match slice {
                            Some(slice) => {
                                render_and_encode_slice(slice, plan, settings, host.workers())
                                    .map_err(Box::<dyn std::error::Error>::from)?
                            }
                            None => Vec::new(),
                        }
                    } else {
                        host.progress(2 * number - 1, total)?;
                        Vec::new()
                    }
                } else {
                    host.progress(2 * number - 1, total)?;
                    Vec::new()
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
    }

    #[cfg(target_family = "wasm")]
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
            let encoded = if let Some(dpi) = dpi {
                let geometry = get_page_geometry(&base.previous_document, number)?;
                if let Some(plan) = plan_render(geometry, dpi) {
                    let viewer = match &mut session {
                        Some(viewer) => viewer,
                        None => session.insert(ViewerSourceSession::request(input, len)?),
                    };
                    let slice = read_selected_page_slice(
                        &viewer.source,
                        viewer.len,
                        &mut viewer.indexes,
                        number,
                        MAX_PDF_BYTES,
                        0,
                        &ReaderSliceOptions::default(),
                    )
                    .ok();
                    host.progress(2 * number - 1, total)?;
                    match slice {
                        Some(slice) => {
                            render_and_encode_slice(slice, plan, settings, host.workers())
                                .map_err(Box::<dyn std::error::Error>::from)?
                        }
                        None => Vec::new(),
                    }
                } else {
                    host.progress(2 * number - 1, total)?;
                    Vec::new()
                }
            } else {
                host.progress(2 * number - 1, total)?;
                Vec::new()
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
