use crate::{
    image, name_has_extension, pdf, tiff_io, too_large_error, validate_image_page_width_points,
    Result, DEFAULT_MAX_IMAGE_PIXELS,
};
use evb_native_support::{
    batch::{decoded_batch_budget, run_ordered_batch, BatchOutput, BatchStep},
    job::{Host, Input, InputProgress, ReadSeek, ReadWriteSeek},
    NativeError, NativeErrorEnvelope,
};
use std::{
    cell::{Cell, RefCell},
    io::{self, BufRead, Read, Seek, SeekFrom, Write},
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use tiff::decoder::Decoder;

const DEFAULT_MAX_IMAGE_INPUT_BYTES: u64 = 512 * 1024 * 1024;
#[cfg(not(any(target_family = "wasm", target_os = "android")))]
const DESKTOP_HARD_MAX_IMAGE_PIXELS: u64 = 512_000_000;

fn combine_limits(host: &impl Host) -> (u64, u64) {
    #[cfg(any(target_family = "wasm", target_os = "android"))]
    {
        let _ = host;
        (DEFAULT_MAX_IMAGE_PIXELS, DEFAULT_MAX_IMAGE_INPUT_BYTES)
    }
    #[cfg(not(any(target_family = "wasm", target_os = "android")))]
    {
        let memory_mb = host.memory_mb().unwrap_or(2048);
        let memory_bytes = (memory_mb as u64).saturating_mul(1024 * 1024);
        let max_pixels =
            (memory_bytes / 16).clamp(DEFAULT_MAX_IMAGE_PIXELS, DESKTOP_HARD_MAX_IMAGE_PIXELS);
        let max_input_bytes = (memory_bytes / 2).max(DEFAULT_MAX_IMAGE_INPUT_BYTES);
        (max_pixels, max_input_bytes)
    }
}

fn decoded_image_weight(name: &str, data: &[u8], max_pixels: u64) -> u64 {
    #[cfg(target_family = "wasm")]
    {
        let _ = (name, max_pixels);
        data.len() as u64
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let ext = Path::new(name)
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("");
        image::estimate_image_bytes_decode_bytes(
            ext,
            data,
            image::PdfImageCompression::Auto,
            max_pixels,
        )
        .saturating_add(data.len() as u64)
    }
}

fn check_cancel(token: &Option<Arc<AtomicBool>>) -> Result<()> {
    if token
        .as_ref()
        .is_some_and(|cancelled| cancelled.load(Ordering::Relaxed))
    {
        return Err(io::Error::from(io::ErrorKind::Interrupted).into());
    }
    Ok(())
}

fn is_unattributed_io(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut current = Some(error);
    while let Some(err) = current {
        if err.downcast_ref::<io::Error>().is_some_and(|io_err| {
            matches!(
                io_err.kind(),
                io::ErrorKind::Interrupted
                    | io::ErrorKind::StorageFull
                    | io::ErrorKind::QuotaExceeded
            )
        }) {
            return true;
        }
        current = err.source();
    }
    false
}

/// Source attribution travels in the existing error envelope, independently of progress units.
pub fn input_error(
    index: usize,
    name: &str,
    page: Option<usize>,
    error: Box<dyn std::error::Error>,
) -> NativeError {
    let NativeErrorEnvelope { code, message } = NativeErrorEnvelope::from_error(error.as_ref());
    if is_unattributed_io(error.as_ref()) {
        return NativeError::new(code, message);
    }
    let detail = serde_json::json!({"input": index, "name": name, "page": page, "detail": message});
    NativeError::new(code, format!("EVB_COMBINE_INPUT\n{detail}"))
}

struct SourcePlan {
    len: Option<u64>,
    stamp: Option<evb_native_support::job::InputStamp>,
    frames: Option<Vec<tiff_io::TiffFrameDescriptor>>,
}

/// The inputs of one run. Progress counts whole inputs; every TIFF page is reported inside its own.
pub struct ImageWorkPlan {
    sources: Vec<SourcePlan>,
    first: usize,
    total: u32,
    max_pixels: u64,
    max_input_bytes: u64,
    budget: u64,
    max_segment_bytes: u64,
    workers: usize,
}

impl ImageWorkPlan {
    #[cfg(test)]
    pub(crate) fn tiff_pages(&self) -> usize {
        self.sources
            .iter()
            .filter_map(|source| source.frames.as_ref())
            .map(Vec::len)
            .sum()
    }
}

/// Read only the TIFF directories, so a damaged or oversized page is named before any is written.
/// Each TIFF tells its pages here, so a host can say how long a book is from the start.
pub fn plan_images(
    host: &impl Host,
    names: &[String],
    first: usize,
    total: usize,
) -> Result<ImageWorkPlan> {
    let (max_pixels, max_input_bytes) = combine_limits(host);
    let budget = decoded_batch_budget(host.memory_mb());
    let max_segment_bytes = budget;
    let all = u32::try_from(total)?;
    let mut told = false;
    let token = host.cancel_flag();
    let workers = if cfg!(target_family = "wasm") {
        1
    } else {
        host.workers()
            .clamp(1, evb_native_support::batch::MAX_BATCH_WORKERS)
    };
    // TIFF's decoder retains three IFD-cycle hash maps and an offset vector.
    // Allow for map capacity growth and the per-worker copies; reserve only
    // the largest active TIFF, not every source's full decoder cache.
    let ifd_bytes = 256u64.saturating_mul(workers as u64);
    let descriptor_bytes = std::mem::size_of::<tiff_io::TiffFrameDescriptor>() as u64;
    let metadata_limit = budget / 2;
    let mut plan_bytes =
        (names.len() as u64).saturating_mul(std::mem::size_of::<SourcePlan>() as u64);
    if plan_bytes >= metadata_limit {
        return Err(too_large_error(
            "Combine input metadata exceeds the job budget".to_owned(),
        ));
    }
    let mut decoder_bytes = 0u64;
    let mut sources = Vec::new();
    sources
        .try_reserve_exact(names.len())
        .map_err(io::Error::other)?;
    for (offset, name) in names.iter().enumerate() {
        check_cancel(&token)?;
        let index = first + offset;
        let (len, stamp, frames) = if name_has_extension(name, &["tif", "tiff"]) {
            let page = Cell::new(None);
            let result = (|| -> Result<_> {
                let stamp = host.input_stamp(index)?;
                let reader = Input::open(host, index)?;
                let len = host.input_len(index)?;
                // Reserve before growing a potentially enormous IFD list, including
                // geometric vector growth and the largest active decoder cache.
                let per_frame = descriptor_bytes.saturating_mul(2).saturating_add(ifd_bytes);
                let affordable = metadata_limit.saturating_sub(plan_bytes) / per_frame;
                let max_frames = tiff_io::DEFAULT_MAX_TIFF_FRAMES
                    .min(usize::try_from(affordable).unwrap_or(usize::MAX));
                if max_frames == 0 {
                    return Err(too_large_error(
                        "TIFF frame metadata exceeds the job budget".to_owned(),
                    ));
                }
                let frames = tiff_io::probe_tiff_frames(
                    reader,
                    name,
                    max_pixels,
                    max_frames,
                    max_segment_bytes,
                    |frame| page.set(Some(frame + 1)),
                    || check_cancel(&token),
                )?;
                if frames.is_empty() {
                    return Err("No decodable TIFF pages".into());
                }
                if stamp != host.input_stamp(index)? {
                    return Err("TIFF input changed during metadata preflight".into());
                }
                Ok((Some(len), stamp, Some(frames)))
            })();
            result.map_err(|error| input_error(index, name, page.get(), error))?
        } else {
            (None, None, None)
        };
        if let Some(frames) = &frames {
            plan_bytes = plan_bytes
                .saturating_add((frames.capacity() as u64).saturating_mul(descriptor_bytes));
            decoder_bytes = decoder_bytes.max((frames.len() as u64).saturating_mul(ifd_bytes));
            if plan_bytes.saturating_add(decoder_bytes) > metadata_limit {
                return Err(input_error(
                    index,
                    name,
                    None,
                    too_large_error("TIFF frame metadata exceeds the job budget".to_owned()),
                )
                .into());
            }
            told = true;
            let place = InputProgress {
                input: index as u32,
                page: None,
                pages: Some(frames.len() as u32),
            };
            host.progress_input(0, all, "reading-pages", place)?;
        }
        sources.push(SourcePlan { len, stamp, frames });
    }
    if total < first + names.len() {
        return Err("Invalid combine input range".into());
    }
    if told {
        host.progress_input(0, all, "pages", InputProgress::default())?;
    }
    let budget = budget
        .saturating_sub(plan_bytes)
        .saturating_sub(decoder_bytes);
    // The optional tiny in-memory spill must never refuse a frame whose
    // codec alone fits. Use the original disk/portable path in that case.
    for source in &mut sources {
        if let Some(frames) = &mut source.frames {
            for frame in frames {
                if frame.tiny_ram_spill && frame.estimated_peak_bytes > budget {
                    frame.estimated_peak_bytes = frame
                        .estimated_peak_bytes
                        .saturating_sub(tiff_io::TINY_TIFF_RAM_SPOOL_BUDGET);
                    frame.tiny_ram_spill = false;
                }
            }
        }
    }
    Ok(ImageWorkPlan {
        sources,
        first,
        total: all,
        max_pixels,
        max_input_bytes,
        budget,
        max_segment_bytes,
        workers,
    })
}

#[derive(Clone, Copy)]
struct Slot<'a> {
    index: usize,
    name: &'a str,
    frame: Option<&'a tiff_io::TiffFrameDescriptor>,
    last_frame: bool,
}

impl Slot<'_> {
    fn page(&self) -> Option<usize> {
        self.frame.map(|frame| frame.index + 1)
    }

    fn error(&self, error: Box<dyn std::error::Error>) -> NativeError {
        input_error(self.index, self.name, self.page(), error)
    }
}

type OwnedReader = Box<dyn ReadSeek + Send>;
type Spool = Box<dyn ReadWriteSeek + Send>;
type OwnedDecoder = Decoder<tiff_io::TiffReader<OwnedReader>>;

/// Fallback for a serial host without private disk spill. Keep fixed-size
/// blocks: growing a single Vec could temporarily retain both old and new
/// whole-page allocations, especially with a rotated page's raw scratch.
const RAM_SPOOL_BLOCK: usize = 64 * 1024;

struct RamSpool {
    blocks: Vec<Vec<u8>>,
    allocated: usize,
    len: usize,
    offset: u64,
    limit: usize,
}

impl RamSpool {
    fn data_limit(budget: u64) -> usize {
        let budget = usize::try_from(budget).unwrap_or(usize::MAX);
        // A growing descriptor Vec can retain its old and new allocation
        // transiently. Four entries per possible block cover that growth and
        // the initial minimum capacity. Raster bytes never move between blocks.
        let descriptors = budget
            .div_ceil(RAM_SPOOL_BLOCK)
            .saturating_mul(std::mem::size_of::<Vec<u8>>())
            .saturating_mul(4);
        budget.saturating_sub(descriptors)
    }

    fn new(budget: u64) -> Self {
        Self {
            blocks: Vec::new(),
            allocated: 0,
            len: 0,
            offset: 0,
            limit: Self::data_limit(budget),
        }
    }

    fn add_block(&mut self) -> io::Result<()> {
        let bytes = RAM_SPOOL_BLOCK.min(self.limit.saturating_sub(self.len));
        let mut block = Vec::new();
        block.try_reserve_exact(bytes).map_err(io::Error::other)?;
        if block.capacity() > self.limit.saturating_sub(self.allocated) {
            return Err(io::Error::other(
                "Encoded TIFF page exceeds this host's bounded memory spill",
            ));
        }
        block.resize(bytes, 0);
        self.blocks.try_reserve(1).map_err(io::Error::other)?;
        self.allocated += block.capacity();
        self.blocks.push(block);
        Ok(())
    }
}

impl Read for RamSpool {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let start = usize::try_from(self.offset).unwrap_or(usize::MAX);
        let n = bytes.len().min(self.len.saturating_sub(start));
        let mut copied = 0;
        while copied < n {
            let pos = start + copied;
            let block = &self.blocks[pos / RAM_SPOOL_BLOCK];
            let at = pos % RAM_SPOOL_BLOCK;
            let take = (n - copied).min(block.len() - at);
            bytes[copied..copied + take].copy_from_slice(&block[at..at + take]);
            copied += take;
        }
        self.offset += n as u64;
        Ok(n)
    }
}

impl Seek for RamSpool {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.offset = match pos {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.offset.checked_add_signed(delta),
            SeekFrom::End(delta) => (self.len as u64).checked_add_signed(delta),
        }
        .ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.offset)
    }
}

impl Write for RamSpool {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.offset != self.len as u64 {
            return Err(io::Error::other("Encoded TIFF spill is append-only"));
        }
        if bytes.len() > self.limit.saturating_sub(self.len) {
            return Err(io::Error::other(
                "Encoded TIFF page exceeds this host's bounded memory spill",
            ));
        }
        let mut copied = 0;
        while copied < bytes.len() {
            if self.len.is_multiple_of(RAM_SPOOL_BLOCK) {
                self.add_block()?;
            }
            let at = self.len % RAM_SPOOL_BLOCK;
            let block = self.blocks.last_mut().expect("live spill block");
            let take = (bytes.len() - copied).min(block.len() - at);
            block[at..at + take].copy_from_slice(&bytes[copied..copied + take]);
            self.len += take;
            self.offset = self.len as u64;
            copied += take;
        }
        Ok(copied)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

enum DecoderWork {
    Cached(Box<OwnedDecoder>),
    Fresh(OwnedReader),
}

enum Work<'a> {
    Raster(Slot<'a>, Vec<u8>),
    Tiff(Slot<'a>, DecoderWork, Option<Spool>),
    // A heavyweight sentinel runs alone; caller-only hosts decode it in finish.
    Serial(Slot<'a>),
}

enum Pages {
    Raster(Vec<(pdf::ImagePage, u16)>),
    Streamed(pdf::StreamedTiffPage, Spool),
}

enum Done<'a> {
    Pages(Slot<'a>, Pages, Option<Box<OwnedDecoder>>),
    Serial(Slot<'a>),
}

fn decode_raster(slot: Slot<'_>, data: Vec<u8>, max_pixels: u64) -> Result<Pages> {
    let name = slot.name;
    let pages = if name_has_extension(name, &["jpeg", "jpg"]) {
        vec![image::read_oriented_jpeg_page(
            data, max_pixels, None, name,
        )?]
    } else if name_has_extension(name, &["png"]) {
        vec![image::read_combine_png_page(&data, max_pixels, None)?]
    } else if name_has_extension(name, &["webp"]) {
        vec![image::read_oriented_decoded_raster_page(
            "webp", &data, max_pixels, None,
        )?]
    } else {
        let mut pages = Vec::new();
        image::visit_image_pages_from_loaded_file_bytes(
            Path::new(name),
            data,
            max_pixels,
            None,
            tiff_io::DEFAULT_MAX_TIFF_FRAMES,
            None,
            |page| {
                pages.push((page, 0));
                Ok(())
            },
        )?;
        pages
    };
    Ok(Pages::Raster(pages))
}

fn decode_frame<R: BufRead + Seek>(
    mut decoder: Decoder<R>,
    slot: Slot<'_>,
    plan: &ImageWorkPlan,
    spool: Option<Spool>,
    token: &Option<Arc<AtomicBool>>,
) -> Result<(Pages, Decoder<R>)> {
    let frame = slot.frame.expect("TIFF frame");
    check_cancel(token)?;
    decoder = decoder.with_limits(tiff_io::job_tiff_limits(frame.estimated_peak_bytes));
    decoder.seek_to_image(frame.index)?;
    if decoder.more_images() == slot.last_frame {
        return Err("TIFF frame count changed after metadata preflight".into());
    }
    check_cancel(token)?;
    if frame.streamed {
        // Codec allocation and encoded RAM spool have distinct reservations.
        let codec_limit = frame
            .estimated_peak_bytes
            .saturating_sub(if frame.tiny_ram_spill {
                tiff_io::TINY_TIFF_RAM_SPOOL_BUDGET
            } else {
                0
            });
        let spool = if spool.is_none() && frame.tiny_ram_spill {
            Some(Box::new(RamSpool::new(tiff_io::TINY_TIFF_RAM_SPOOL_BUDGET)) as Spool)
        } else {
            spool
        };
        let ram_limit = plan.budget.saturating_sub(frame.estimated_peak_bytes);
        if spool.is_none()
            && frame.raw_spill_bytes != 0
            && frame.raw_spill_bytes >= RamSpool::data_limit(ram_limit) as u64
        {
            return Err(too_large_error(
                "Oriented TIFF raw spill exceeds this host's bounded memory budget".to_owned(),
            ));
        }
        let mut spool = spool.unwrap_or_else(|| {
            Box::new(RamSpool::new(if frame.tiny_ram_spill {
                tiff_io::TINY_TIFF_RAM_SPOOL_BUDGET
            } else {
                ram_limit
            }))
        });
        let page = tiff_io::decode_streamed_tiff_frame(
            &mut decoder,
            &mut spool,
            None,
            plan.max_segment_bytes.min(codec_limit),
            || check_cancel(token),
        )?;
        spool.flush()?;
        Ok((Pages::Streamed(page, spool), decoder))
    } else {
        let actual =
            tiff_io::legacy_tiff_frame_peak_bytes(&mut decoder, plan.max_pixels, slot.name)?;
        if actual > frame.estimated_peak_bytes {
            return Err(too_large_error(format!(
                "TIFF frame requires {actual} bytes, exceeding its {} byte preflight reservation",
                frame.estimated_peak_bytes,
            )));
        }
        let (page, decoder) =
            tiff_io::decode_tiff_pdf_frame(decoder, slot.name, plan.max_pixels, None)?;
        check_cancel(token)?;
        Ok((Pages::Raster(vec![(page, 0)]), decoder))
    }
}

fn emit_pages<W: Write>(
    pdf: &mut pdf::PdfWriter<W>,
    pages: Pages,
    count: &mut usize,
    token: &Option<Arc<AtomicBool>>,
) -> Result<()> {
    match pages {
        Pages::Raster(pages) => {
            for (page, rotation) in pages {
                check_cancel(token)?;
                pdf.add_image_page(&page, None, None, rotation)?;
                *count += 1;
            }
        }
        Pages::Streamed(page, mut spool) => {
            check_cancel(token)?;
            pdf.add_streamed_tiff_page(&page, &mut *spool, None, None, 0, || check_cancel(token))?;
            *count += 1;
        }
    }
    Ok(())
}

/// Consume a contiguous run of images from a plan shared with the surrounding combine.
pub fn write_images_planned(
    host: &impl Host,
    output: impl Write,
    names: &[String],
    first: usize,
    plan: &ImageWorkPlan,
    width: Option<f64>,
) -> Result<usize> {
    let width = validate_image_page_width_points(width)?;
    let token = host.cancel_flag();
    let mut count = 0;
    // Decoder metadata grows linearly across monotonic frame indices, not one
    // full IFD walk per page. Keep only readers belonging to the active source.
    let active = Cell::new(None);
    let decoders = RefCell::new(Vec::<Box<OwnedDecoder>>::new());
    let serial = RefCell::new(None);
    let mut writer = pdf::write_pdf_to_writer(output, None, width, |pdf| {
        let slots = names.iter().enumerate().flat_map(|(offset, name)| {
            let index = first + offset;
            let source = &plan.sources[index - plan.first];
            let units = source.frames.as_ref().map_or(1, Vec::len);
            (0..units).map(move |frame| Slot {
                index,
                name,
                frame: source.frames.as_ref().map(|frames| &frames[frame]),
                last_frame: frame + 1 == units,
            })
        });
        run_ordered_batch(
            slots,
            host.workers().min(plan.workers),
            plan.budget,
            |slot| {
                let step = (|| -> Result<BatchStep<Work<'_>, Box<dyn std::error::Error>>> {
                    check_cancel(&token)?;
                    if active.get() != Some(slot.index) {
                        active.set(Some(slot.index));
                        decoders.borrow_mut().clear();
                        serial.borrow_mut().take();
                        if let Some(len) = plan.sources[slot.index - plan.first].len {
                            let actual = host
                                .input_len(slot.index)
                                .map_err(|e| slot.error(e.into()))?;
                            let stamp = host
                                .input_stamp(slot.index)
                                .map_err(|e| slot.error(e.into()))?;
                            if actual != len || stamp != plan.sources[slot.index - plan.first].stamp
                            {
                                return Err(slot
                                    .error("TIFF input changed after metadata preflight".into())
                                    .into());
                            }
                        }
                    }
                    if let Some(frame) = slot.frame {
                        if frame.estimated_peak_bytes > plan.budget {
                            return Err(slot
                                .error(too_large_error(format!(
                                    "TIFF frame requires {} bytes; job budget is {} bytes",
                                    frame.estimated_peak_bytes, plan.budget,
                                )))
                                .into());
                        }
                        let decoder = if let Some(decoder) = decoders.borrow_mut().pop() {
                            Some(DecoderWork::Cached(decoder))
                        } else {
                            host.worker_reader(slot.index)
                                .map_err(|e| slot.error(e.into()))?
                                .map(DecoderWork::Fresh)
                        };
                        if let Some(decoder) = decoder {
                            let spool: Option<Spool> = if frame.tiny_ram_spill {
                                Some(Box::new(RamSpool::new(tiff_io::TINY_TIFF_RAM_SPOOL_BUDGET)))
                            } else if frame.streamed {
                                host.worker_spool(&format!("tiff-{}-{}", slot.index, frame.index))
                                    .map_err(|e| slot.error(e.into()))?
                            } else {
                                None
                            };
                            let weight = if frame.streamed && spool.is_none() {
                                plan.budget
                            } else {
                                frame.estimated_peak_bytes
                            };
                            Ok(BatchStep::Work {
                                input: Work::Tiff(slot, decoder, spool),
                                weight,
                            })
                        } else {
                            Ok(BatchStep::Work {
                                input: Work::Serial(slot),
                                weight: plan.budget,
                            })
                        }
                    } else {
                        let data = (|| -> Result<_> {
                        let len=host.input_len(slot.index)?;
                        if len > plan.max_input_bytes {
                            return Err(too_large_error("Image is too large to combine".to_owned()));
                        }
                        // Header is a scheduling hint, not trust authority. The
                        // same raster owner verifies the complete metadata/CRC
                        // before any larger packed image is admitted.
                        if name_has_extension(slot.name,&["png"]) && len>=29 {
                            let mut header=[0u8;29];
                            host.read_at(slot.index,0,&mut header)?;
                            if &header[..16]==b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"
                                && header[24..29]==[1,0,0,0,0]
                            {
                                let w=u32::from_be_bytes(header[16..20].try_into().expect("PNG width"));
                                let h=u32::from_be_bytes(header[20..24].try_into().expect("PNG height"));
                                if u64::from(w)*u64::from(h)>plan.max_pixels {
                                    let reservation=image::large_packed_png_reservation(len);
                                    if reservation>plan.budget {
                                        return Err(too_large_error("Packed PNG exceeds this job's memory budget".to_owned()));
                                    }
                                    let reader=std::io::BufReader::new(Input::open(host,slot.index)?);
                                    if !image::preflight_large_packed_png(reader,plan.max_pixels)? {
                                        return Err(too_large_error("PNG requiring pixel normalization exceeds the ordinary pixel limit".to_owned()));
                                    }
                                    return Ok(None);
                                }
                            }
                        }
                        Ok(Some(host.input(slot.index)?))
                    })()
                    .map_err(|e| slot.error(e))?;
                        let Some(data) = data else {
                            return Ok(BatchStep::Work {
                                input: Work::Serial(slot),
                                weight: plan.budget,
                            });
                        };
                        let weight = decoded_image_weight(slot.name, &data, plan.max_pixels);
                        Ok(BatchStep::Work {
                            input: Work::Raster(slot, data),
                            weight,
                        })
                    }
                })();
                // A failure waits for its turn, so the first bad input is the one named.
                Ok(step.unwrap_or_else(BatchStep::Ready))
            },
            |work, _| {
                let done = (|| -> std::result::Result<Done<'_>, NativeError> {
                    match work {
                        Work::Raster(slot, data) => {
                            let pages = decode_raster(slot, data, plan.max_pixels)
                                .map_err(|e| slot.error(e))?;
                            Ok(Done::Pages(slot, pages, None))
                        }
                        Work::Tiff(slot, reader, spool) => {
                            let decoder = match reader {
                                DecoderWork::Cached(decoder) => *decoder,
                                DecoderWork::Fresh(reader) => tiff_io::job_tiff_decoder(
                                    reader,
                                    slot.frame.expect("TIFF frame").estimated_peak_bytes,
                                )
                                .map_err(|e| slot.error(e))?,
                            };
                            let (pages, decoder) = decode_frame(decoder, slot, plan, spool, &token)
                                .map_err(|e| slot.error(e))?;
                            Ok(Done::Pages(slot, pages, Some(Box::new(decoder))))
                        }
                        Work::Serial(slot) => Ok(Done::Serial(slot)),
                    }
                })();
                Ok::<_, NativeError>(done)
            },
            |out| {
                let done = match out {
                    BatchOutput::Worked(done) => done?,
                    BatchOutput::Ready(error) => return Err(error),
                };
                let (slot, pages) = match done {
                    Done::Pages(slot, pages, decoder) => {
                        if let Some(decoder) = decoder {
                            if active.get() == Some(slot.index) {
                                decoders.borrow_mut().push(decoder);
                            }
                        }
                        (slot, pages)
                    }
                    Done::Serial(slot) if slot.frame.is_none() => {
                        let data = (|| -> Result<_> {
                            let len = host.input_len(slot.index)?;
                            if len > plan.max_input_bytes
                                || image::large_packed_png_reservation(len) > plan.budget
                            {
                                return Err(too_large_error(
                                    "Packed PNG exceeds this job's memory budget".to_owned(),
                                ));
                            }
                            let size = usize::try_from(len)?;
                            let mut data = Vec::new();
                            data.try_reserve_exact(size).map_err(io::Error::other)?;
                            data.resize(size, 0);
                            host.read_at(slot.index, 0, &mut data)?;
                            Ok(data)
                        })()
                        .map_err(|e| slot.error(e))?;
                        let page = image::read_large_packed_png_page(&data, plan.max_pixels)
                            .map_err(|e| slot.error(e))?;
                        (slot, Pages::Raster(vec![page]))
                    }
                    Done::Serial(slot) => {
                        let cached = serial.borrow_mut().take();
                        let decoder = match cached {
                            Some((index, decoder)) if index == slot.index => decoder,
                            _ => tiff_io::job_tiff_decoder(
                                Input::open(host, slot.index).map_err(|e| slot.error(e.into()))?,
                                slot.frame.expect("TIFF frame").estimated_peak_bytes,
                            )
                            .map_err(|e| slot.error(e))?,
                        };
                        let (pages, decoder) = decode_frame(decoder, slot, plan, None, &token)
                            .map_err(|e| slot.error(e))?;
                        serial.replace(Some((slot.index, decoder)));
                        (slot, pages)
                    }
                };
                emit_pages(pdf, pages, &mut count, &token).map_err(|error| {
                    if error
                        .downcast_ref::<io::Error>()
                        .is_some_and(|err| err.kind() == io::ErrorKind::Interrupted)
                    {
                        error
                    } else {
                        Box::new(slot.error(error))
                    }
                })?;
                if let Some(page) = slot.page() {
                    let place = InputProgress {
                        input: slot.index as u32,
                        page: Some(page as u32),
                        pages: None,
                    };
                    host.progress_input(slot.index as u32, plan.total, "pages", place)?;
                }
                if slot.last_frame {
                    host.progress(slot.index as u32 + 1, plan.total)?;
                }
                Ok(())
            },
        )?;
        check_cancel(&token)
    })?;
    writer.flush()?;
    check_cancel(&token)?;
    Ok(count)
}

pub fn write_images(
    host: &impl Host,
    output: impl Write,
    names: &[String],
    first: usize,
    total: usize,
    width: Option<f64>,
) -> Result<usize> {
    let plan = plan_images(host, names, first, total)?;
    write_images_planned(host, output, names, first, &plan, width)
}

#[test]
fn ram_tiff_spool_reads_across_blocks_and_appends_after_orientation_reads() {
    let budget = (3 * RAM_SPOOL_BLOCK + 1024) as u64;
    let mut spool = RamSpool::new(budget);
    let raw: Vec<u8> = (0..RAM_SPOOL_BLOCK + 9).map(|i| (i % 251) as u8).collect();
    spool.write_all(&raw).unwrap();
    spool
        .seek(SeekFrom::Start((RAM_SPOOL_BLOCK - 5) as u64))
        .unwrap();
    let mut crossing = [0u8; 12];
    spool.read_exact(&mut crossing).unwrap();
    assert_eq!(&crossing, &raw[RAM_SPOOL_BLOCK - 5..RAM_SPOOL_BLOCK + 7]);

    // Rotated rows read from the raw region, then the continuous encoder
    // restores its independent append position in the same spill.
    assert_eq!(spool.seek(SeekFrom::End(0)).unwrap(), raw.len() as u64);
    let encoded = vec![0xa7; RAM_SPOOL_BLOCK + 13];
    spool.write_all(&encoded).unwrap();
    spool.seek(SeekFrom::Start((raw.len() - 5) as u64)).unwrap();
    let mut join = [0u8; 10];
    spool.read_exact(&mut join).unwrap();
    assert_eq!(&join[..5], &raw[raw.len() - 5..]);
    assert_eq!(&join[5..], &[0xa7; 5]);

    let before = spool.seek(SeekFrom::End(0)).unwrap() as usize;
    let remaining = spool.limit - before;
    assert!(spool.write_all(&vec![0; remaining + 1]).is_err());
    assert_eq!(spool.seek(SeekFrom::End(0)).unwrap(), before as u64);
    spool.write_all(&vec![0; remaining]).unwrap();
    assert_eq!(spool.seek(SeekFrom::End(0)).unwrap(), spool.limit as u64);
    assert!(spool.write_all(&[1]).is_err());
    assert!(
        spool
            .allocated
            .saturating_add(spool.blocks.capacity() * std::mem::size_of::<Vec<u8>>())
            <= budget as usize
    );
    assert_eq!(spool.blocks.len(), spool.limit.div_ceil(RAM_SPOOL_BLOCK));
    assert_eq!(
        spool.blocks.last().unwrap().len(),
        spool.limit % RAM_SPOOL_BLOCK
    );
    spool.seek(SeekFrom::Start(0)).unwrap();
    assert!(spool.write_all(&[0]).is_err());
    let mut first = [0];
    spool.read_exact(&mut first).unwrap();
    assert_eq!(first, [raw[0]]);
    spool.seek(SeekFrom::End(1)).unwrap();
    assert_eq!(spool.read(&mut first).unwrap(), 0);
}

#[cfg(all(test, not(any(target_family = "wasm", target_os = "android"))))]
#[test]
fn desktop_combine_admits_96mp_image_within_memory_budget() {
    use std::io;

    struct BudgetHost {
        image: Vec<u8>,
        memory_mb: Option<usize>,
    }

    impl Host for BudgetHost {
        fn input_len(&self, index: usize) -> io::Result<u64> {
            (index == 0)
                .then_some(self.image.len() as u64)
                .ok_or_else(|| io::ErrorKind::NotFound.into())
        }
        fn read_at(&self, index: usize, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
            if index != 0 {
                return Err(io::ErrorKind::NotFound.into());
            }
            let start = offset as usize;
            let end = start
                .checked_add(buffer.len())
                .filter(|&e| e <= self.image.len())
                .ok_or(io::ErrorKind::UnexpectedEof)?;
            buffer.copy_from_slice(&self.image[start..end]);
            Ok(())
        }
        fn create(&self, _name: &str) -> io::Result<Box<dyn Write + '_>> {
            Ok(Box::new(io::sink()))
        }
        fn scratch(&self, _name: &str) -> io::Result<Option<Vec<u8>>> {
            Ok(None)
        }
        fn scratch_len(&self, _name: &str) -> io::Result<Option<u64>> {
            Ok(None)
        }
        fn read_scratch_at(&self, _name: &str, _offset: u64, _buffer: &mut [u8]) -> io::Result<()> {
            Err(io::ErrorKind::NotFound.into())
        }
        fn rename(&self, _from: &str, _to: &str) -> io::Result<()> {
            Ok(())
        }
        fn remove(&self, _name: &str) -> io::Result<()> {
            Ok(())
        }
        fn progress(&self, _completed: u32, _total: u32) -> io::Result<()> {
            Ok(())
        }
        fn workers(&self) -> usize {
            1
        }
        fn memory_mb(&self) -> Option<usize> {
            self.memory_mb
        }
    }

    // 12,000 x 8,000 = 96 MP exceeds the legacy 80 MP fixed ceiling.
    let (w, h) = (12_000u16, 8_000u16);
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, 50)
        .encode(
            &vec![128u8; usize::from(w) * usize::from(h)],
            w,
            h,
            jpeg_encoder::ColorType::Luma,
        )
        .unwrap();

    // Small memory budget (512 MiB) stays clamped at the 80 MP floor and refuses 96 MP.
    let small_host = BudgetHost {
        image: jpeg.clone(),
        memory_mb: Some(512),
    };
    assert_eq!(combine_limits(&small_host).0, DEFAULT_MAX_IMAGE_PIXELS);
    let mut out = Vec::new();
    assert!(write_images(&small_host, &mut out, &["big.jpg".into()], 0, 1, None).is_err());

    // Desktop 2 GiB budget scales the ceiling to 128 MP and admits the 96 MP image.
    let desktop_host = BudgetHost {
        image: jpeg,
        memory_mb: Some(2048),
    };
    assert!(combine_limits(&desktop_host).0 >= 96_000_000);
    let mut out = Vec::new();
    let pages = write_images(&desktop_host, &mut out, &["big.jpg".into()], 0, 1, None).unwrap();
    assert_eq!(pages, 1);
    assert!(out.starts_with(b"%PDF-"));
}

#[test]
fn input_error_keeps_storage_full_and_quota_exceeded_unattributed() {
    for kind in [
        io::ErrorKind::StorageFull,
        io::ErrorKind::QuotaExceeded,
        io::ErrorKind::Interrupted,
    ] {
        let error = input_error(2, "scan.tif", Some(4), Box::new(io::Error::from(kind)));
        assert!(
            !error.to_string().starts_with("EVB_COMBINE_INPUT\n"),
            "unexpected input wrapper for {kind:?}: {error}"
        );
    }

    let wrapped = input_error(
        2,
        "scan (os error 28).png",
        None,
        too_large_error("Image is too large to combine"),
    );
    assert!(wrapped.to_string().starts_with("EVB_COMBINE_INPUT\n"));
}
