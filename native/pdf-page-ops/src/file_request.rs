//! PDF edits and reads over immutable inputs and a private, readable stage.
use super::*;
use std::{cell::Cell, io};
use FileOperation::*;

#[cfg(not(any(target_family = "wasm", target_os = "android")))]
#[path = "tile_runs.rs"]
mod tile_runs;

/// Operations that take positionally readable sources and an optional sink.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum FileOperation {
    TextBoxAppearance,
    SaveMutations,
    SaveMutationsReported,
    OcrTextLayer,
    ParseAnnotationsToSink,
    AnnotationNameIndex,
    ReadPageSizesSidecar,
    DecryptFile,
    RecompressImagesFile,
    ReplacePageImagesFile,
    SplitPagesFile,
    OverlayTextFile,
    PrintLayoutFile,
    EmbeddedShapeIndex,
    PlacedImageSource,
    CropFile,
    RemoveCropFile,
    EqualizePageSizes,
    SplitPagesInTwo,
    RepairPageTreeFile,
    ExtractMrcLayerFile,
    RenderScanCleanupRasterFile,
    ReadPageDisplayList,
    DecodePageImageFile,
    ReadViewerData,
    ReadViewerSlice,
    #[cfg(any(not(target_family = "wasm"), feature = "optimization"))]
    RenderPageTile,
    ExtractMrcDecodedFile,
    GetPageGeometry,
    ReadCatalog,
    ReadOpeningCatalog,
    Conformance,
    OcrTextVisibility,
    ReadPageSizes,
    AppendAdmission,
    InspectScanCleanupPdfFile,
    ClassifyPageImages,
    InspectPdfOptimize,
    Sha256SourceFile,
    DeletePages,
    DeletePagesAndPruneBookmarks,
    ExtractPages,
    ReorderPages,
    InsertPages,
    MergePages,
}

/// A file-backed operation supplied by a Rust caller.
/// The payload is the operation's existing wire payload (for example JSON
/// instructions or password bytes). Page numbers are one-based.
pub struct FileRequest<'a> {
    pub operation: FileOperation,
    pub source_count: u32,
    pub after_page: u32,
    pub pages: &'a [u32],
    pub payload: &'a [u8],
}

/// Positional file I/O for the shared file request executor. Sources remain
/// readable for the duration of a request, including page-copy verification.
pub trait FileRequestIo: Clone {
    /// Only file hosts with a revision-fenced viewer may retain a prepared page.
    #[cfg(not(any(target_family = "wasm", target_os = "android")))]
    fn tile_source(&self) -> Option<(&str, std::time::SystemTime)> {
        None
    }

    /// Bytes the prepared pages may retain together. The newest page stays
    /// even if it needs more, so the default keeps just that one.
    #[cfg(not(any(target_family = "wasm", target_os = "android")))]
    fn tile_pages_bytes(&self) -> usize {
        0
    }

    /// Whether a picture too large for the page's cache stays decoded for the
    /// next tile. Such a host calls [`release_held_tile_pictures`] when no
    /// further tile follows.
    #[cfg(not(any(target_family = "wasm", target_os = "android")))]
    fn holds_tile_picture(&self) -> bool {
        false
    }

    /// A tile draws a picture whose data ends early, so its last rows are
    /// blank. Only a host that puts tiles on a screen takes it. For any other,
    /// and for print, the tile fails.
    #[cfg(any(not(target_family = "wasm"), feature = "optimization"))]
    fn shows_partial_tile(&self) -> bool {
        false
    }

    /// Only a desktop host opts in to validating and drawing larger pictures in bands.
    #[cfg(any(not(target_family = "wasm"), feature = "optimization"))]
    fn tile_image_budget(&self) -> evb_pdf_tile::ImageBudget {
        evb_pdf_tile::ImageBudget::default()
    }

    /// Duplicate the open source only when an oversized compressed image
    /// needs range reads beyond the lifetime of this request.
    #[cfg(not(any(target_family = "wasm", target_os = "android")))]
    fn tile_scan_file(&self) -> io::Result<std::fs::File> {
        Err(io::ErrorKind::Unsupported.into())
    }

    /// Expands what a host interned in a tile's slice options. Only preparing
    /// a page calls it, so the prepared-page key keeps the compact options.
    fn tile_slice<'a>(&self, options: &'a str) -> io::Result<std::borrow::Cow<'a, str>> {
        Ok(std::borrow::Cow::Borrowed(options))
    }

    fn source_len(&self, source: u32) -> io::Result<u64>;
    fn source_read(&self, source: u32, offset: u64, buffer: &mut [u8]) -> io::Result<()>;
    fn sink_write(&self, offset: u64, buffer: &[u8]) -> io::Result<()>;
    fn sink_read(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()>;

    /// Reports progress `(completed, total)` and returns `Interrupted` if cancelled.
    fn progress(&self, _completed: u32, _total: u32) -> io::Result<()> {
        Ok(())
    }
}

/// Drops this thread's prepared tile pages.
#[cfg(not(any(target_family = "wasm", target_os = "android")))]
pub fn release_prepared_tile_pages() {
    PREPARED_PAGES.take();
}

/// Frees the pictures kept for the next tile, but no page.
#[cfg(not(any(target_family = "wasm", target_os = "android")))]
pub fn release_held_tile_pictures() {
    let mut pages = PREPARED_PAGES.take();
    for (_, page) in &mut pages {
        page.hold_oversized_picture(false);
        page.release_view();
    }
    PREPARED_PAGES.set(pages);
}

/// Bytes this thread's prepared tile pages retain, for tests of their limit.
#[doc(hidden)]
#[cfg(not(any(target_family = "wasm", target_os = "android")))]
pub fn prepared_tile_page_bytes() -> usize {
    let pages = PREPARED_PAGES.take();
    let bytes = pages.iter().map(|(_, page)| page.retained_bytes()).sum();
    PREPARED_PAGES.set(pages);
    bytes
}

/// Fonts and raster scratch are not part of a page's retained bytes, so small
/// pages need a limit of their own. It covers the pages in view and read ahead.
#[cfg(not(any(target_family = "wasm", target_os = "android")))]
const MAX_PREPARED_PAGES: usize = 8;

#[cfg(not(any(target_family = "wasm", target_os = "android")))]
#[derive(PartialEq)]
struct TileKey {
    path: String,
    modified: std::time::SystemTime,
    len: u64,
    revision: String,
    page: u32,
    options: String,
}

#[cfg(not(any(target_family = "wasm", target_os = "android")))]
impl TileKey {
    /// Whether a page prepared for `self` is still current beside `next`:
    /// the same document, and not the same page before or after an edit.
    fn current_beside(&self, next: &Self) -> bool {
        self.path == next.path
            && self.modified == next.modified
            && self.len == next.len
            && self.revision == next.revision
            && (self.page != next.page || self.options == next.options)
    }
}

#[cfg(not(any(target_family = "wasm", target_os = "android")))]
type PreparedPages = Vec<(TileKey, evb_pdf_tile::SinglePageSlice)>;

#[cfg(not(any(target_family = "wasm", target_os = "android")))]
thread_local! {
    /// Least recently used first.
    static PREPARED_PAGES: Cell<PreparedPages> = const { Cell::new(Vec::new()) };
}

/// Evicts the least recently used pages over `limit`, but keeps the last `kept`.
#[cfg(not(any(target_family = "wasm", target_os = "android")))]
fn trim_prepared_pages(pages: &mut PreparedPages, limit: usize, kept: usize) {
    let mut bytes: usize = pages.iter().map(|(_, page)| page.retained_bytes()).sum();
    while pages.len() > kept && (bytes > limit || pages.len() > MAX_PREPARED_PAGES) {
        bytes -= pages.remove(0).1.retained_bytes();
    }
}

/// Keeps a page for the next tile. A page prepared for a `preview` is the
/// first to go, so it never takes the place of one the viewer draws.
#[cfg(not(any(target_family = "wasm", target_os = "android")))]
fn keep_prepared_page(
    (key, preview): (TileKey, bool),
    page: evb_pdf_tile::SinglePageSlice,
    limit: usize,
) {
    let mut pages = PREPARED_PAGES.take();
    pages.insert(if preview { 0 } else { pages.len() }, (key, page));
    trim_prepared_pages(&mut pages, limit, 1);
    PREPARED_PAGES.set(pages);
}

struct HostSource<H> {
    index: u32,
    host: H,
}

impl<H: FileRequestIo> ByteSource for HostSource<H> {
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        self.host.source_read(self.index, offset, buffer)
    }

    fn copy_range(&self, mut offset: u64, mut len: u64, output: &mut impl Write) -> io::Result<()> {
        let mut buffer = vec![0; len.min(1 << 20) as usize];
        while len > 0 {
            let count = len.min(buffer.len() as u64) as usize;
            self.read_at(offset, &mut buffer[..count])?;
            output.write_all(&buffer[..count])?;
            offset += count as u64;
            len -= count as u64;
        }
        Ok(())
    }
}

/// Page dictionaries often sit next to each other. After two overlapping probes,
/// read a window in the direction of the walk. Isolated pages between large
/// streams still cost just the requested bytes. Never share across file requests.
#[derive(Default)]
struct OpeningWindow {
    last: Option<u64>,
    start: u64,
    bytes: Vec<u8>,
}

struct OpeningSource<S> {
    source: S,
    len: u64,
    window: std::cell::RefCell<OpeningWindow>,
}

impl<S: ByteSource> ByteSource for OpeningSource<S> {
    fn read_at(&self, offset: u64, out: &mut [u8]) -> io::Result<()> {
        const PROBE: u64 = evb_pdf_reader::pdf_source::FIRST_WINDOW_BYTES as u64;
        const WINDOW: u64 = 8 * PROBE;
        if out.len() as u64 != PROBE || offset.checked_add(PROBE).is_none_or(|end| end > self.len) {
            return self.source.read_at(offset, out);
        }
        let end = offset + PROBE;
        let mut window = self.window.borrow_mut();
        let previous = window.last.replace(offset);
        if offset < window.start || end > window.start + window.bytes.len() as u64 {
            let Some(last) = previous.filter(|&at| at != offset && at.abs_diff(offset) < PROBE)
            else {
                return self.source.read_at(offset, out);
            };
            let (start, stop) = if offset < last {
                (end.saturating_sub(WINDOW), end)
            } else {
                (offset, offset.saturating_add(WINDOW).min(self.len))
            };
            if stop - start == PROBE {
                return self.source.read_at(offset, out);
            }
            window.start = start;
            window.bytes.resize((stop - start) as usize, 0);
            if self.source.read_at(start, &mut window.bytes).is_err() {
                // A bad sector outside the requested range must not prevent opening.
                window.bytes.clear();
                return self.source.read_at(offset, out);
            }
        }
        let at = (offset - window.start) as usize;
        out.copy_from_slice(&window.bytes[at..at + out.len()]);
        Ok(())
    }

    fn copy_range(&self, offset: u64, len: u64, output: &mut impl Write) -> io::Result<()> {
        self.source.copy_range(offset, len, output)
    }
}

struct HostSink<'a, H> {
    host: &'a H,
    len: &'a Cell<u64>,
}

impl<H: FileRequestIo> Write for HostSink<'_, H> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let at = self.len.get();
        self.host.sink_write(at, buffer)?;
        self.len.set(at + buffer.len() as u64);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<H: FileRequestIo> ByteSource for HostSink<'_, H> {
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        self.host.sink_read(offset, buffer)
    }

    fn copy_range(&self, _offset: u64, _len: u64, _output: &mut impl Write) -> io::Result<()> {
        Err(io::Error::other("The output is not copied from"))
    }
}

/// Executes typed file-backed PDF operations against one host.
pub struct FileRequestRunner<H> {
    host: H,
    sink_len: Cell<u64>,
}

impl<H: FileRequestIo> FileRequestRunner<H> {
    pub fn new(host: H) -> Self {
        Self {
            host,
            sink_len: Cell::new(0),
        }
    }

    fn source(&self, index: u32) -> HostSource<H> {
        HostSource {
            index,
            host: self.host.clone(),
        }
    }

    fn sink(&self) -> HostSink<'_, H> {
        HostSink {
            host: &self.host,
            len: &self.sink_len,
        }
    }

    fn source_len(&self, index: u32) -> Result<u64> {
        self.host.source_len(index).map_err(io_domain_error)
    }

    pub fn execute(&self, request: FileRequest<'_>) -> Result<FileReport> {
        let FileRequest {
            operation,
            source_count,
            after_page,
            pages,
            payload: tail,
        } = request;
        self.sink_len.set(0);
        match operation {
            TextBoxAppearance => {
                if source_count > 1 || !pages.is_empty() {
                    return Err(
                        "A text box preview accepts at most one original appearance source".into(),
                    );
                }
                let mut request = parse_text_box_appearance_request(tail)?;
                let needs_source = request.text_boxes.iter().any(|input| {
                    input
                        .text_box
                        .original_appearance
                        .as_ref()
                        .is_some_and(|a| a.source_annotation_id.is_some())
                });
                if needs_source != (source_count == 1) {
                    return Err(
                        "The text box preview and original appearance source do not match".into(),
                    );
                }
                if needs_source {
                    hydrate_text_box_original_appearances_from_source(
                        request
                            .text_boxes
                            .iter_mut()
                            .map(|input| &mut input.text_box),
                        SourcePdf::open(self.source(0), self.source_len(0)?)?,
                    )?;
                }
                let result = build_text_box_appearance_pdf(request)?;
                self.sink()
                    .write_all(&result.data)
                    .map_err(io_domain_error)?;
                return Ok(FileReport {
                    page_count: 1,
                    data: serde_json::to_vec(&result.metadata)?,
                });
            }
            SaveMutations => return self.save_mutations(after_page, tail, source_count, false),
            SaveMutationsReported => {
                return self.save_mutations(after_page, tail, source_count, true)
            }
            OcrTextLayer => return self.ocr_text_layer(after_page, tail, source_count),
            ParseAnnotationsToSink => {
                return self.parse_annotations_to_sink(pages, tail, source_count)
            }
            AnnotationNameIndex => {
                return self.annotation_name_index_to_sink(pages, tail, source_count)
            }
            ReadPageSizesSidecar => {
                return self.read_page_sizes_sidecar_to_sink(
                    after_page != 0,
                    pages,
                    tail,
                    source_count,
                )
            }
            DecryptFile => return self.decrypt_file(pages, tail, source_count),
            RecompressImagesFile => return self.recompress_images_file(pages, tail, source_count),
            ReplacePageImagesFile => {
                return self.replace_page_images_file(pages, tail, source_count)
            }
            SplitPagesFile => return self.split_pages_file(pages, tail, source_count),
            OverlayTextFile => return self.overlay_text_file(pages, tail, source_count),
            PrintLayoutFile => return self.print_layout_file(pages, tail, source_count),
            EmbeddedShapeIndex => {
                return self.embedded_shape_index_to_sink(pages, tail, source_count)
            }
            PlacedImageSource => {
                return self.placed_image_source_to_sink(pages, tail, source_count)
            }
            CropFile => return self.crop_file(after_page != 0, pages, tail, source_count),
            RemoveCropFile => return self.remove_crop_file(pages, tail, source_count),
            EqualizePageSizes => return self.equalize_page_sizes_file(pages, tail, source_count),
            SplitPagesInTwo => return self.split_pages_in_two_file(pages, tail, source_count),
            RepairPageTreeFile => return self.repair_page_tree_file(pages, tail, source_count),
            ExtractMrcLayerFile => return self.extract_mrc_layer_file(pages, tail, source_count),
            RenderScanCleanupRasterFile => {
                return self.render_scan_cleanup_raster_file(pages, tail, source_count)
            }
            #[cfg(any(not(target_family = "wasm"), feature = "optimization"))]
            RenderPageTile => {
                #[cfg(not(any(target_family = "wasm", target_os = "android")))]
                use evb_pdf_tile::ViewRect;
                use evb_pdf_tile::{Rendered, SinglePageSlice, TileBackground, MAX_TILE_PIXELS};

                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Tile<'a> {
                    width: u32,
                    height: u32,
                    opaque: bool,
                    matrix: [f64; 6],
                    #[cfg(not(any(target_family = "wasm", target_os = "android")))]
                    revision: Option<String>,
                    #[cfg(not(any(target_family = "wasm", target_os = "android")))]
                    #[serde(default, rename = "pixelRuns")]
                    pixel_runs: bool,
                    /// A small picture of a page that needs no further tile. It
                    /// never takes the place of a page kept for the viewer.
                    #[cfg(not(any(target_family = "wasm", target_os = "android")))]
                    #[serde(default)]
                    preview: bool,
                    /// Only gets the page ready for the tiles to come. Nothing is drawn.
                    #[cfg(not(any(target_family = "wasm", target_os = "android")))]
                    #[serde(default)]
                    prepare: bool,
                    /// The tiles about to be requested with this one, from its
                    /// corner. See [`SinglePageSlice::render_view_tile`].
                    #[cfg(not(any(target_family = "wasm", target_os = "android")))]
                    view: Option<[i32; 4]>,
                    #[serde(borrow)]
                    slice: &'a serde_json::value::RawValue,
                }
                let [page] = pages else {
                    return Err("A tile needs one page".into());
                };
                if source_count != 1 || *page == 0 {
                    return Err("A tile needs a single PDF and a one-based page".into());
                }
                let tile: Tile<'_> = serde_json::from_slice(tail)?;
                // Match PDF_PAGE_IMAGE_REQUEST_SCHEMA. The public viewer region can
                // span more pixels than the rasterizer allows in a single tile.
                let (width, height) = (tile.width, tile.height);
                if width == 0 || height == 0 {
                    return Err("Empty PDF viewer tile".into());
                }
                if width.max(height) > 32_768 || width * height > 16_777_216 {
                    return Err(domain_error(
                        NativeErrorCode::TooLarge,
                        "PDF viewer tile exceeds the page image limit",
                    ));
                }
                let len = self.source_len(0)?;
                let options = tile.slice.get();
                let images = self.host.tile_image_budget();
                let prepare = || -> Result<SinglePageSlice> {
                    let options = self.host.tile_slice(options).map_err(io_domain_error)?;
                    let mut session = ViewerSourceSession::request(self.source(0), len)?;
                    let range = images.accepts_file_scans().then(Cell::default);
                    let slice = pdf_source::viewer::appearances::read_selected_slice(
                        &mut session,
                        *page,
                        options.as_bytes(),
                        0,
                        range.as_ref(),
                    )?;
                    let budget = images.clone();
                    #[cfg(not(any(target_family = "wasm", target_os = "android")))]
                    let budget = if let Some(scan) = range.and_then(Cell::into_inner) {
                        let file = self.host.tile_scan_file().map_err(io_domain_error)?;
                        // The reader checked the source range. The inflater
                        // limits every read to that range, including replays.
                        budget.with_file_scan(
                            scan.object,
                            scan.len.try_into()?,
                            move |start, dst| ByteSource::read_at(&file, scan.offset + start, dst),
                        )
                    } else {
                        budget
                    };
                    Ok(SinglePageSlice::open_with_image_budget(slice, budget)?)
                };
                #[cfg(any(target_family = "wasm", target_os = "android"))]
                let mut page = prepare()?;
                #[cfg(not(any(target_family = "wasm", target_os = "android")))]
                let limit = self.host.tile_pages_bytes();
                #[cfg(not(any(target_family = "wasm", target_os = "android")))]
                let (key, mut page) = {
                    // A pan only changes the output matrix. Reuse the parsed PDF,
                    // compiled drawing and bounded raster scratch across requests.
                    let key = tile.revision.and_then(|revision| {
                        let (path, modified) = self.host.tile_source()?;
                        (!revision.is_empty()
                            && revision.len() + path.len() + options.len() <= 65536)
                            .then(|| TileKey {
                                path: path.to_owned(),
                                modified,
                                len,
                                revision,
                                page: *page,
                                options: options.to_owned(),
                            })
                    });
                    // Drop outdated pages before opening another, and every page
                    // on an unversioned request. A failed render drops its own,
                    // a cancelled one does not.
                    let mut pages = PREPARED_PAGES.take();
                    pages
                        .retain(|(old, _)| key.as_ref().is_some_and(|key| old.current_beside(key)));
                    let cached = pages
                        .iter()
                        .position(|(old, _)| Some(old) == key.as_ref())
                        .map(|index| pages.remove(index).1)
                        .and_then(|mut page| page.reuse_with_image_budget(&images).then_some(page));
                    // Only one oversized picture is ever decoded at a time.
                    for (_, page) in &pages {
                        page.hold_oversized_picture(false);
                    }
                    if cached.is_none() {
                        trim_prepared_pages(&mut pages, limit, 0);
                    }
                    PREPARED_PAGES.set(pages);
                    let new_preview = tile.preview && cached.is_none();
                    let page = match cached {
                        Some(page) => page,
                        None => prepare()?,
                    };
                    // A preview only keeps a new page whose preparation takes
                    // much longer than drawing it.
                    let kept = !new_preview || page.has_drawing();
                    (key.filter(|_| kept).map(|key| (key, new_preview)), page)
                };
                #[cfg(not(any(target_family = "wasm", target_os = "android")))]
                if tile.prepare {
                    if let Some(key) = key {
                        keep_prepared_page(key, page, limit);
                    }
                    return Ok(written_response(1));
                }
                #[cfg(not(any(target_family = "wasm", target_os = "android")))]
                if self.host.holds_tile_picture() && key.is_some() {
                    page.hold_oversized_picture(true);
                }
                let background = if tile.opaque {
                    TileBackground::OpaqueWhite
                } else {
                    TileBackground::Transparent
                };
                // Stream whole rows to the sink. With the viewer bounds above,
                // two half-height strips plus a two-row overlap fit the tile cap.
                const GUTTER: u32 = 2;
                let rows = if width * height <= MAX_TILE_PIXELS {
                    height
                } else {
                    height.div_ceil(2)
                };
                let stride = width as usize * 4;
                #[cfg(not(any(target_family = "wasm", target_os = "android")))]
                let mut runs = tile.pixel_runs;
                #[cfg(not(any(target_family = "wasm", target_os = "android")))]
                let view = tile
                    .view
                    .and_then(|[x, y, width, height]| {
                        let (width, height) = (width.try_into().ok()?, height.try_into().ok()?);
                        Some(ViewRect {
                            x,
                            y,
                            width,
                            height,
                        })
                    })
                    .unwrap_or(ViewRect {
                        x: 0,
                        y: 0,
                        width,
                        height,
                    });
                for y in (0..height).step_by(rows as usize) {
                    let top = y.saturating_sub(GUTTER);
                    let end = (y + rows).min(height);
                    let bottom = (end + GUTTER).min(height);
                    let mut matrix = tile.matrix;
                    matrix[5] -= f64::from(top);
                    #[cfg(not(any(target_family = "wasm", target_os = "android")))]
                    let drawn = if rows == height {
                        page.render_view_tile(width, height, background, matrix, view)
                    } else {
                        page.render_tile(width, bottom - top, background, matrix)
                    };
                    #[cfg(any(target_family = "wasm", target_os = "android"))]
                    let drawn = page.render_tile(width, bottom - top, background, matrix);
                    let drawn = drawn.and_then(|tile| match tile {
                        Rendered::Partial(pixels)
                            if !is_for_print(options) && self.host.shows_partial_tile() =>
                        {
                            Ok(pixels)
                        }
                        tile => tile.complete(),
                    });
                    let mut pixels = match drawn {
                        Ok(pixels) => pixels,
                        Err(error) => {
                            // The next request often wants this page again.
                            #[cfg(not(any(target_family = "wasm", target_os = "android")))]
                            if let Some(key) =
                                key.filter(|_| error.code == NativeErrorCode::Timeout)
                            {
                                keep_prepared_page(key, page, limit);
                            }
                            return Err(error.into());
                        }
                    };
                    let strip =
                        &mut pixels[(y - top) as usize * stride..(end - top) as usize * stride];
                    #[cfg(not(any(target_family = "wasm", target_os = "android")))]
                    if runs {
                        if let Some(size) = tile_runs::encode(strip) {
                            self.sink()
                                .write_all(&strip[..size])
                                .map_err(io_domain_error)?;
                            continue;
                        }
                        if y == 0 {
                            runs = false;
                        } else {
                            // A second strip without repeats is one literal run.
                            let count = (strip.len() / 4) as u32;
                            self.sink()
                                .write_all(&count.to_le_bytes())
                                .map_err(io_domain_error)?;
                        }
                    }
                    self.sink().write_all(strip).map_err(io_domain_error)?;
                }
                #[cfg(not(any(target_family = "wasm", target_os = "android")))]
                {
                    if let Some(key) = key {
                        keep_prepared_page(key, page, limit);
                    }
                    if runs {
                        return Ok(FileReport {
                            page_count: 1,
                            data: br#""rgba-rle""#.to_vec(),
                        });
                    }
                }
                return Ok(written_response(1));
            }
            DecodePageImageFile => return self.decode_page_image_file(pages, tail, source_count),
            ExtractMrcDecodedFile => {
                return self.extract_mrc_decoded_file(pages, tail, source_count)
            }
            GetPageGeometry
            | ReadCatalog
            | ReadOpeningCatalog
            | Conformance
            | OcrTextVisibility
            | ReadPageSizes
            | AppendAdmission
            | ReadPageDisplayList
            | ReadViewerData
            | ReadViewerSlice
            | InspectScanCleanupPdfFile
            | ClassifyPageImages
            | InspectPdfOptimize
            | Sha256SourceFile => {
                return self.read_source(operation, after_page, pages, tail, source_count)
            }
            ExtractPages => {}
            _ if !tail.is_empty() => return Err("Unexpected PDF operation payload".into()),
            _ => {}
        }
        let edit = match operation {
            DeletePages => PageStructureEdit::Delete(pages),
            DeletePagesAndPruneBookmarks => PageStructureEdit::DeleteAndPruneBookmarks(pages),
            ExtractPages => {
                let options = if tail.is_empty() {
                    crate::page_structure_edit::ExtractOptions::default()
                } else {
                    #[derive(serde::Deserialize)]
                    #[serde(rename_all = "camelCase", deny_unknown_fields)]
                    struct ExtractPagesPayload {
                        #[serde(default = "default_true")]
                        include_attachments: bool,
                        #[serde(default = "default_true")]
                        include_metadata: bool,
                    }
                    fn default_true() -> bool {
                        true
                    }
                    let parsed: ExtractPagesPayload =
                        parse_json_sidecar_bytes(tail, "extract pages options")?;
                    crate::page_structure_edit::ExtractOptions {
                        include_attachments: parsed.include_attachments,
                        include_metadata: parsed.include_metadata,
                    }
                };
                PageStructureEdit::Extract { pages, options }
            }
            ReorderPages => PageStructureEdit::Reorder(pages),
            InsertPages => PageStructureEdit::Insert { after_page },
            MergePages => PageStructureEdit::Merge,
            _ => return Err("Operation takes no page structure edit".into()),
        };
        let mut sources = open_page_structure_sources(
            (0..source_count).map(|index| Ok((self.source(index), self.source_len(index)?))),
        )?;
        let subset = edit_page_structure(edit, &sources)?;
        self.sink_len.set(0);
        subset
            .write(&sources, io::BufWriter::with_capacity(1 << 20, self.sink()))?
            .into_inner()
            .map_err(|error| io_domain_error(error.into_error()))?;
        subset.verify_releasing_sources(&mut sources, &self.sink(), self.sink_len.get())?;
        let mut report = written_response(subset.page_count);
        if !subset.damaged_attachments.is_empty() || !subset.disabled_actions.is_empty() {
            report.data = serde_json::to_vec(
                &serde_json::json!({ "damagedAttachments": subset.damaged_attachments, "disabledActions": subset.disabled_actions }),
            )?;
        }
        Ok(report)
    }

    /// Reads source 0, the one source a read takes.
    fn read_source(
        &self,
        operation: FileOperation,
        after_page: u32,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        let valid_shape = source_count == 1
            && match operation {
                OcrTextVisibility | InspectScanCleanupPdfFile => true,
                ClassifyPageImages => tail.is_empty(),
                ReadCatalog => pages.is_empty(),
                ReadViewerSlice => pages.len() == 1 && pages[0] != 0 && !tail.is_empty(),
                ReadViewerData => pages.is_empty() && !tail.is_empty(),
                GetPageGeometry => pages.len() == 1 && tail.is_empty(),
                ReadPageDisplayList => pages.len() == 1 && pages[0] != 0 && tail.is_empty(),
                _ => pages.is_empty() && tail.is_empty(),
            };
        if !valid_shape {
            return Err("A read takes one source and no other input".into());
        }
        let len = self.source_len(0)?;
        let opening_source = || OpeningSource {
            source: self.source(0),
            len,
            window: Default::default(),
        };
        match operation {
            ReadViewerSlice => {
                let mut session = ViewerSourceSession::request(self.source(0), len)?;
                let bytes = pdf_source::viewer::evb_read_viewer_slice_with_prefix(
                    &mut session,
                    pages[0],
                    tail,
                    0,
                )?;
                self.sink().write_all(&bytes).map_err(io_domain_error)?;
                Ok(written_response(1))
            }
            ReadViewerData => {
                let mut session = ViewerSourceSession::request(self.source(0), len)?;
                FileReport::json(pdf_source::viewer::evb_read_viewer_data(
                    &mut session,
                    tail,
                )?)
            }
            ReadPageDisplayList => {
                let mut session = ViewerSourceSession::request(self.source(0), len)?;
                FileReport::json(pdf_source::viewer::evb_read_page_display_list(
                    &mut session,
                    pages[0],
                )?)
            }
            GetPageGeometry => FileReport::json(serde_json::to_vec(
                &get_page_geometry_from_source(self.source(0), len, pages[0])?,
            )?),
            ReadPageSizes if after_page == 0 => {
                FileReport::json(read_page_geometry_table(opening_source(), len, false)?)
            }
            ReadPageSizes => FileReport::json(read_page_geometry_table(self.source(0), len, true)?),
            AppendAdmission => {
                let admission = if after_page == 0 {
                    append_admission_of_source(self.source(0), len)?
                } else {
                    append_admission_of_source_desktop(self.source(0), len)?
                };
                FileReport::json(serde_json::to_vec(&append_admission_json(admission))?)
            }
            ReadCatalog | ReadOpeningCatalog => {
                let include_bookmarks = operation == ReadCatalog;
                let source = &if include_bookmarks {
                    SourcePdf::open_catalog_projection(self.source(0), len, true)?.document
                } else {
                    SourcePdf::open_catalog_projection(opening_source(), len, false)?.document
                };
                let catalog = if tail.is_empty() {
                    let mut catalog = read_pdf_document_catalog_with_opening_page(source);
                    if let (ReadOpeningCatalog, Some(fields)) = (operation, catalog.as_object_mut())
                    {
                        fields.remove("bookmarks");
                        if catalog_reads_right_to_left(source) {
                            fields.insert("rightToLeft".into(), true.into());
                        }
                    }
                    if let Some(kind) = catalog_xfa_form(source) {
                        catalog["xfaForm"] = kind.into();
                    }
                    match catalog_extras(source) {
                        Ok((files, metadata)) => {
                            if files {
                                catalog["hasAttachments"] = true.into();
                            }
                            if metadata {
                                catalog["hasMetadata"] = true.into();
                            }
                        }
                        Err(_) => catalog["extrasUnknown"] = true.into(),
                    }
                    catalog
                } else {
                    let mutations: NativeMutationsFile =
                        parse_json_sidecar_bytes(tail, "native mutations")?;
                    let mut bookmarks = mutations.bookmarks.ok_or("Missing bookmarks")?;
                    outline::names::resolve_bookmark_source_targets(source, &mut bookmarks.items)?;
                    serde_json::json!({ "bookmarks": bookmarks.items })
                };
                FileReport::json(serde_json::to_vec(&catalog)?)
            }
            Conformance if after_page == 8 => FileReport::json(serde_json::to_vec(
                &serde_json::json!({"isSigned": signature_only(&self.source(0), len)?}),
            )?),
            Conformance => {
                const CONFORMANCE_FLAG_STRICT: u32 = 1 << 0;
                const CONFORMANCE_FLAG_WITH_MARKERS: u32 = 1 << 1;
                const CONFORMANCE_FLAG_MARKERS_ONLY: u32 = 1 << 2;
                const ALL_CONFORMANCE_FLAGS: u32 = CONFORMANCE_FLAG_STRICT
                    | CONFORMANCE_FLAG_WITH_MARKERS
                    | CONFORMANCE_FLAG_MARKERS_ONLY;
                if after_page & !ALL_CONFORMANCE_FLAGS != 0 {
                    return Err("Invalid pdf-conformance flags".into());
                }
                let strict = (after_page & CONFORMANCE_FLAG_STRICT) != 0;
                let with_markers = (after_page & CONFORMANCE_FLAG_WITH_MARKERS) != 0;
                let markers_only = (after_page & CONFORMANCE_FLAG_MARKERS_ONLY) != 0;
                if markers_only && (strict || with_markers) {
                    return Err(
                    "pdf-conformance --markers-only cannot be combined with --strict or --with-markers"
                        .into(),
                );
                }
                let payload = if markers_only {
                    serde_json::to_vec(&scan_pdf_marker_evidence(&self.source(0), len, false)?)?
                } else {
                    serde_json::to_vec(&pdf_conformance_facts_from_source(
                        &self.source(0),
                        len,
                        strict,
                    )?)?
                };
                FileReport::json(payload)
            }
            InspectScanCleanupPdfFile => {
                let page_range = if tail.is_empty() {
                    None
                } else {
                    let spec = std::str::from_utf8(tail)
                        .ok()
                        .and_then(|value| value.strip_prefix("range:"))
                        .and_then(|value| value.split_once(':'))
                        .and_then(|(first, last)| {
                            Some((first.parse::<u32>().ok()?, last.parse::<u32>().ok()?))
                        })
                        .filter(|(first, last)| *first >= 1 && *last >= *first)
                        .ok_or_else(|| {
                            domain_error(
                                NativeErrorCode::InvalidRequest,
                                "Invalid inspectScanCleanupPdfFile tail option",
                            )
                        })?;
                    if !pages.is_empty() {
                        return Err(domain_error(
                        NativeErrorCode::InvalidRequest,
                        "inspectScanCleanupPdfFile cannot combine an explicit page list with a page range",
                    ));
                    }
                    Some(spec)
                };
                let report = if let Some((first_page, last_page)) = page_range {
                    let mut session = ScanCleanupSourceSession::open(self.source(0), len)?;
                    inspect_scan_cleanup_pdf_range_session(&mut session, first_page, last_page)?
                } else {
                    inspect_scan_cleanup_pdf_source(self.source(0), len, pages)?
                };
                FileReport::json(report)
            }
            ClassifyPageImages => {
                if after_page != 0 {
                    return Err("classify-page-images takes no flags".into());
                }
                FileReport::json(classify_page_images_from_source(
                    self.source(0),
                    len,
                    pages,
                )?)
            }
            InspectPdfOptimize => {
                if after_page != 0 {
                    return Err("inspect-pdf-optimize takes no flags".into());
                }
                FileReport::json(inspect_pdf_optimize_from_source(self.source(0), len)?)
            }
            Sha256SourceFile => {
                if after_page != 0 {
                    return Err("sha256-source-file takes no flags".into());
                }
                let sha256 = sha256_source_hex(&self.source(0), len).map_err(io_domain_error)?;
                FileReport::json(serde_json::to_vec(
                    &serde_json::json!({ "sha256": sha256, "byteLength": len }),
                )?)
            }
            _ => FileReport::json(crate::ocr_layer::visibility::dispatch_ocr_text_visibility(
                self.source(0),
                len,
                pages,
                tail,
            )?),
        }
    }

    fn parse_annotations_to_sink(
        &self,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count != 1 {
            return Err("Annotation parse takes one source".into());
        }
        let modified_at = if tail.is_empty() {
            "D:19700101000000Z"
        } else {
            std::str::from_utf8(tail).map_err(|_| "modifiedAt must be UTF-8 text")?
        };
        let len = self.source_len(0)?;
        self.sink_len.set(0);
        let page_slice = if pages.is_empty() { None } else { Some(pages) };
        let (page_count, locked_reply_parents) = write_annotation_parse_from_source(
            self.source(0),
            len,
            modified_at,
            page_slice,
            |bytes| self.sink().write_all(bytes).map_err(io_domain_error),
        )?;
        let mut response = written_response(page_count);
        if !locked_reply_parents.is_empty() {
            response.data.extend(serde_json::to_vec(&serde_json::json!({
                "lockedReplyParents": locked_reply_parents,
            }))?);
        }
        Ok(response)
    }

    fn annotation_name_index_to_sink(
        &self,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count != 1 || !pages.is_empty() || !tail.is_empty() {
            return Err("Annotation name index takes one source and no other input".into());
        }
        let len = self.source_len(0)?;
        self.sink_len.set(0);
        let page_count = write_annotation_name_index_to_sink(self.source(0), len, |bytes| {
            self.sink().write_all(bytes).map_err(io_domain_error)
        })?;
        Ok(written_response(page_count))
    }

    fn read_page_sizes_sidecar_to_sink(
        &self,
        metadata_only: bool,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count != 1 || !pages.is_empty() || !tail.is_empty() {
            return Err("Page sizes sidecar takes one source and no other input".into());
        }
        let len = self.source_len(0)?;
        self.sink_len.set(0);
        let page_count =
            write_page_sizes_sidecar_to_sink(self.source(0), len, metadata_only, |bytes| {
                self.sink().write_all(bytes).map_err(io_domain_error)
            })?;
        Ok(written_response(page_count))
    }

    fn decrypt_file(&self, pages: &[u32], tail: &[u8], source_count: u32) -> Result<FileReport> {
        if source_count != 1 || !pages.is_empty() {
            return Err("Decrypt takes one source and optional password bytes".into());
        }
        if tail.len() > MAX_PASSWORD_BYTES {
            return Err(
                format!("PDF password exceeds the {MAX_PASSWORD_BYTES}-byte ceiling").into(),
            );
        }
        let password = if tail.is_empty() {
            None
        } else {
            Some(std::str::from_utf8(tail).map_err(|_| {
                domain_error(
                    NativeErrorCode::InvalidRequest,
                    "PDF password must be UTF-8 text",
                )
            })?)
        };
        let len = self.source_len(0)?;
        self.sink_len.set(0);
        let mut writer = io::BufWriter::with_capacity(1 << 20, self.sink());
        let report = decrypt_source_to_sink(self.source(0), len, password, &mut writer)?;
        writer
            .into_inner()
            .map_err(|error| io_domain_error(error.into_error()))?;
        FileReport::json(serde_json::to_vec(&report)?)
    }

    fn recompress_images_file(
        &self,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count != 1 || !pages.is_empty() {
            return Err("recompress-images takes one source and JSON instructions".into());
        }
        let len = self.source_len(0)?;
        self.sink_len.set(len);
        let (page_count, report) =
            recompress_images_to_source(self.source(0), len, tail, |revision| {
                self.append_to_source_file(len, revision)
            })?;
        let mut response = written_response(page_count);
        response.data.extend(report);
        Ok(response)
    }

    fn replace_page_images_file(
        &self,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count < 1 || !pages.is_empty() {
            return Err("replace-page-images takes a source and JSON instructions".into());
        }
        let len = self.source_len(0)?;
        self.sink_len.set(len);
        let (page_count, report) = replace_page_images_to_source(
            self.source(0),
            len,
            tail,
            |index| {
                let source = u32::try_from(index)
                    .ok()
                    .and_then(|index| index.checked_add(1))
                    .filter(|source| *source < source_count)
                    .ok_or_else(|| {
                        domain_error(
                        NativeErrorCode::InvalidRequest,
                        "replace-page-images names a replacement PDF the request does not carry",
                    )
                    })?;
                let rep_len = self.source_len(source)?;
                if rep_len > MAX_ENCODED_PDF_BYTES as u64 {
                    return Err(domain_error(
                        NativeErrorCode::TooLarge,
                        "Replacement PDF exceeds the byte admission ceiling",
                    ));
                }
                let mut bytes = vec![0; rep_len as usize];
                self.source(source)
                    .read_at(0, &mut bytes)
                    .map_err(io_domain_error)?;
                Ok(bytes)
            },
            |revision| self.append_to_source_file(len, revision),
        )?;
        let mut response = written_response(page_count);
        response.data.extend(report);
        Ok(response)
    }

    fn split_pages_file(
        &self,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count != 1 || !pages.is_empty() {
            return Err("split-pages takes one source and JSON instructions".into());
        }
        let len = self.source_len(0)?;
        self.sink_len.set(0);
        let mut writer = io::BufWriter::with_capacity(1 << 20, self.sink());
        let (page_count, report) = split_pages_to_sink(
            self.source(0),
            len,
            &parse_split_pages(tail)?,
            &mut writer,
            |revision| self.append_to_source_file(len, revision),
        )?;
        writer
            .into_inner()
            .map_err(|error| io_domain_error(error.into_error()))?;
        let mut response = written_response(page_count);
        response.data.extend(report);
        Ok(response)
    }

    fn overlay_text_file(
        &self,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count != 2 || !pages.is_empty() {
            return Err(
                "overlay-text takes target and original sources plus JSON instructions".into(),
            );
        }
        let target_len = self.source_len(0)?;
        let orig_len = self.source_len(1)?;
        self.sink_len.set(0);
        let mut writer = io::BufWriter::with_capacity(1 << 20, self.sink());
        let (page_count, report) = overlay_text_to_sink(
            || self.source(0),
            target_len,
            || self.source(1),
            orig_len,
            || self.sink(),
            tail,
            &mut writer,
            |len, revision| self.append_overlay_to_source_file(len, revision),
        )?;
        writer
            .into_inner()
            .map_err(|error| io_domain_error(error.into_error()))?;
        let mut response = written_response(page_count);
        response.data.extend(report);
        Ok(response)
    }

    fn embedded_shape_index_to_sink(
        &self,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count != 1 || !pages.is_empty() || !tail.is_empty() {
            return Err("Embedded shape index takes one source and no other input".into());
        }
        let len = self.source_len(0)?;
        self.sink_len.set(0);
        let page_count = write_embedded_shape_index_to_sink(self.source(0), len, |bytes| {
            self.sink().write_all(bytes).map_err(io_domain_error)
        })?;
        Ok(written_response(page_count))
    }

    fn placed_image_source_to_sink(
        &self,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Image {
            object_number: u32,
            generation_number: u16,
        }
        if source_count != 1 || !pages.is_empty() {
            return Err("A placed image source takes one source and no pages".into());
        }
        let image: Image = parse_json_sidecar_bytes(tail, "placed image")?;
        let len = self.source_len(0)?;
        self.sink_len.set(0);
        let bytes = placed_image_source(
            self.source(0),
            len,
            (image.object_number, image.generation_number),
        )?;
        self.sink().write_all(&bytes).map_err(io_domain_error)?;
        Ok(written_response(0))
    }

    fn crop_file(
        &self,
        physical: bool,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count != 1 || pages.is_empty() {
            return Err("crop takes one source and at least one page".into());
        }
        let payload: CropMarginsPayload = parse_json_sidecar_bytes(tail, "crop margins")?;
        let margins = CropMargins {
            physical,
            top: payload.top,
            bottom: payload.bottom,
            left: payload.left,
            right: payload.right,
        };
        let len = self.source_len(0)?;
        let page_count = crop_pages_to_source(self.source(0), len, pages, margins, |revision| {
            self.append_to_source_file(len, revision)
        })?;
        Ok(written_response(page_count))
    }

    fn remove_crop_file(
        &self,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count != 1 || pages.is_empty() || !tail.is_empty() {
            return Err("remove-crop takes one source and at least one page".into());
        }
        let len = self.source_len(0)?;
        let page_count =
            remove_crop_from_pages_to_source(self.source(0), len, pages, |revision| {
                self.append_to_source_file(len, revision)
            })?;
        Ok(written_response(page_count))
    }

    fn equalize_page_sizes_file(
        &self,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count != 1 || !pages.is_empty() || tail.is_empty() {
            return Err(domain_error(
                NativeErrorCode::InvalidRequest,
                "equalize-page-sizes takes one source and JSON instructions",
            ));
        }
        let len = self.source_len(0)?;
        let (page_count, report) = equalize_page_sizes_to_source(
            self.source(0),
            len,
            tail,
            |completed, total| {
                self.host
                    .progress(completed, total)
                    .map_err(io_domain_error)
            },
            |revision| self.append_to_source_file(len, revision),
        )?;
        let mut response = written_response(page_count);
        response.data.extend(report);
        Ok(response)
    }

    fn split_pages_in_two_file(
        &self,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count != 1 || !pages.is_empty() || tail.is_empty() {
            return Err(domain_error(
                NativeErrorCode::InvalidRequest,
                "split-pages-in-two takes one source and JSON instructions",
            ));
        }
        let len = self.source_len(0)?;
        self.sink_len.set(0);
        let mut writer = io::BufWriter::with_capacity(1 << 20, self.sink());
        let (page_count, report) = split_pages_in_two_to_sink(
            self.source(0),
            len,
            tail,
            &mut writer,
            |completed, total| {
                self.host
                    .progress(completed, total)
                    .map_err(io_domain_error)
            },
            |revision| self.append_to_source_file(len, revision),
        )?;
        writer
            .into_inner()
            .map_err(|error| io_domain_error(error.into_error()))?;
        Ok(FileReport {
            page_count,
            data: report,
        })
    }

    fn repair_page_tree_file(
        &self,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count != 1 || !pages.is_empty() || !tail.is_empty() {
            return Err("repair-page-tree takes one source and no other input".into());
        }
        let len = self.source_len(0)?;
        let page_count = repair_page_tree_to_source(self.source(0), len, |revision| {
            self.append_to_source_file(len, revision)
        })?;
        Ok(written_response(page_count))
    }

    fn extract_mrc_layer_file(
        &self,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count != 1 || !pages.is_empty() || tail.is_empty() {
            return Err(domain_error(
                NativeErrorCode::InvalidRequest,
                "extract-mrc-layer takes one source and a JSON descriptor",
            ));
        }
        let len = self.source_len(0)?;
        self.sink_len.set(0);
        let outcome = extract_mrc_layer_from_source(self.source(0), len, tail, &mut self.sink())?;
        let written_pages = match &outcome {
            ExtractMrcLayerOutcome::Extracted(_) => 1,
            ExtractMrcLayerOutcome::Unsupported { .. } => 0,
        };
        let mut response = written_response(written_pages);
        response.data.extend(serde_json::to_vec(&outcome)?);
        Ok(response)
    }

    fn render_scan_cleanup_raster_file(
        &self,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count != 1 || !pages.is_empty() || tail.is_empty() {
            return Err(domain_error(
                NativeErrorCode::InvalidRequest,
                "render-scan-cleanup-raster takes one source and a JSON request",
            ));
        }
        let len = self.source_len(0)?;
        self.sink_len.set(0);
        let mut session = ScanCleanupSourceSession::open(self.source(0), len)?;
        let report = render_scan_cleanup_raster_session(&mut session, tail, &mut self.sink())?;
        let written_pages = match &report {
            RenderScanCleanupRasterFileReport::Rendered { .. } => 1,
            RenderScanCleanupRasterFileReport::Unsupported { .. } => 0,
        };
        let mut response = written_response(written_pages);
        response.data.extend(serde_json::to_vec(&report)?);
        Ok(response)
    }

    fn extract_mrc_decoded_file(
        &self,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count != 1 || !pages.is_empty() || tail.is_empty() {
            return Err(domain_error(
                NativeErrorCode::InvalidRequest,
                "extract-mrc-decoded takes one source and a JSON request",
            ));
        }
        let len = self.source_len(0)?;
        self.sink_len.set(0);
        let mut session = ScanCleanupSourceSession::open(self.source(0), len)?;
        let outcome = extract_mrc_decoded_session(&mut session, tail, &mut self.sink())?;
        let written_pages = match &outcome {
            ExtractMrcDecodedOutcome::Extracted(_) => 1,
            ExtractMrcDecodedOutcome::Unsupported { .. }
            | ExtractMrcDecodedOutcome::Failed { .. } => 0,
        };
        let mut response = written_response(written_pages);
        response.data.extend(serde_json::to_vec(&outcome)?);
        Ok(response)
    }

    fn decode_page_image_file(
        &self,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        use crate::viewer_resources::images::DecodePageImageReport;

        if source_count != 1 || !pages.is_empty() || tail.is_empty() {
            return Err(domain_error(
                NativeErrorCode::InvalidRequest,
                "decode-page-image takes one source and a JSON request",
            ));
        }
        let len = self.source_len(0)?;
        self.sink_len.set(0);
        let mut session = ViewerSourceSession::request(self.source(0), len)?;
        let report =
            pdf_source::viewer::evb_decode_page_image(&mut session, tail, &mut self.sink())?;
        let written_pages = match &report {
            DecodePageImageReport::Decoded { .. } => 1,
            DecodePageImageReport::Unsupported { .. } => 0,
        };
        let mut response = written_response(written_pages);
        response.data.extend(serde_json::to_vec(&report)?);
        Ok(response)
    }

    fn print_layout_file(
        &self,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count != 1 {
            return Err("print-layout takes one source".into());
        }
        let len = self.source_len(0)?;
        self.sink_len.set(0);
        let (pages_out, _wrote, report) = print_layout::print_layout_to_source(
            self.source(0),
            len,
            pages,
            tail,
            |revision| self.append_to_source_file(len, revision),
            self.sink(),
        )?;
        let mut response = written_response(pages_out);
        response.data.extend(report);
        Ok(response)
    }

    /// Appends the searchable text layer the JSON instructions in `payload`
    /// describe to source 0, whose file is also the sink, from the serialized
    /// page layers in the sources after it. When `after_page != 0` (desktop),
    /// streams 64-page batches onto `self.sink()` with one shared OCR font cache.
    fn ocr_text_layer(
        &self,
        after_page: u32,
        payload: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count < 2 {
            return Err("An OCR text layer reads its document and at least one page layer".into());
        }
        let len = self.source_len(0)?;
        let read_page = |index: usize| {
            let source = u32::try_from(index)
                .ok()
                .and_then(|index| index.checked_add(1))
                .filter(|source| *source < source_count)
                .ok_or("ocr-text-layer names an OCR page layer the request does not carry")?;
            // An empty or oversized page layer is refused by its length, unread.
            let page_len = self.source_len(source)?;
            if page_len == 0 || page_len > MAX_OCR_PAGE_LAYER_BYTES {
                return Err(ocr_page_layer_length_error(page_len, format!("{index}")));
            }
            let mut bytes = vec![0; page_len as usize];
            self.source(source)
                .read_at(0, &mut bytes)
                .map_err(io_domain_error)?;
            Ok(bytes)
        };
        let page_count = if after_page != 0 {
            ocr_text_layer_to_source_batched(
                self.source(0),
                len,
                payload,
                read_page,
                |len, revision| self.append_to_source_file(len, revision),
            )?
        } else {
            ocr_text_layer_to_source(self.source(0), len, payload, read_page, |revision| {
                self.append_to_source_file(len, revision)
            })?
        };
        Ok(written_response(page_count))
    }

    /// Writes `revision` after the `len` bytes of source 0's file and returns what
    /// the file then holds there. Empty revisions remain a no-op so no-op saves
    /// copy 0 bytes and do not publish a staged file.
    fn append_to_source_file(&self, len: u64, revision: &[u8]) -> Result<Vec<u8>> {
        self.sink_len.set(len);
        self.sink().write_all(revision).map_err(io_domain_error)?;
        let mut written = vec![0; revision.len()];
        if !revision.is_empty() {
            self.sink()
                .read_at(len, &mut written)
                .map_err(io_domain_error)?;
        }
        Ok(written)
    }

    /// Overlay-staging variant of `append_to_source_file`: a 0-byte revision still
    /// invokes `self.sink()::write(&[])` so the host materializes source 0 into the
    /// staging sink before the batched overlay reads it back.
    fn append_overlay_to_source_file(&self, len: u64, revision: &[u8]) -> Result<Vec<u8>> {
        self.sink_len.set(len);
        write_overlay_append_revision_to_sink(&mut self.sink(), len, revision)
    }

    /// Appends the revision a mutation payload makes to source 0, whose file is
    /// also the sink: the bytes it writes past the source's length are the host's
    /// to commit or cut. For `SaveMutations` (`include_delete_effects == false`),
    /// source 1 when given holds original appearances. For `SaveMutationsReported`
    /// (`include_delete_effects == true`), `after_page != 0` means source 1 holds
    /// original appearances, and any additional sources carry placed-image sidecars
    /// referenced by `bytesSourceIndex`.
    fn save_mutations(
        &self,
        after_page: u32,
        payload: &[u8],
        source_count: u32,
        include_delete_effects: bool,
    ) -> Result<FileReport> {
        let (mut mutations, modified_at) = parse_mutation_payload(payload)?;
        let has_appearance_source = if include_delete_effects {
            after_page != 0
        } else {
            source_count == 2
        };
        if !include_delete_effects && source_count > 2 {
            return Err("A save reads its document and at most one appearance source".into());
        }
        if source_count < 1 || (has_appearance_source && source_count < 2) {
            return Err("A save requires its document source".into());
        }
        if has_appearance_source {
            hydrate_text_box_original_appearances_from_source(
                &mut mutations.text_boxes,
                SourcePdf::open(self.source(1), self.source_len(1)?)?,
            )?;
        }
        let first_image_source = if has_appearance_source { 2 } else { 1 };
        hydrate_placed_images_from_host_sources(
            &mutations.placed_images,
            |index| {
                if index < first_image_source || index >= source_count {
                    return Err(domain_error(
                        NativeErrorCode::InvalidRequest,
                        "Placed image references an out-of-range host source",
                    ));
                }
                self.source_len(index)
            },
            |index| self.source(index),
        )?;
        let len = self.source_len(0)?;
        let append = append_native_mutations_to_source(
            self.source(0),
            len,
            &mutations,
            &modified_at,
            |revision| self.append_to_source_file(len, revision),
        )?;
        let mut response = written_response(append.page_count);
        if include_delete_effects {
            response.data.extend(serialize_native_save_report(
                &append.identity_bindings,
                append.annotation_delete_effects.as_ref(),
            )?);
        } else {
            response
                .data
                .extend(serde_json::to_vec(&append.identity_bindings)?);
        }
        Ok(response)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CropMarginsPayload {
    top: f64,
    bottom: f64,
    left: f64,
    right: f64,
}

fn catalog_extras(document: &Document) -> Result<(bool, bool)> {
    fn value<'a>(
        doc: &'a Document,
        dictionary: &'a Dictionary,
        key: &[u8],
    ) -> Result<Option<&'a Object>> {
        let Ok(raw) = dictionary.get(key) else {
            return Ok(None);
        };
        let resolved = doc.resolved(raw)?;
        Ok((!resolved.is_null()).then_some(resolved))
    }
    let catalog = document.catalog()?;
    let portfolio = value(document, catalog, b"Collection")?
        .map(Object::as_dict)
        .transpose()?
        .is_some_and(|dictionary| !dictionary.is_empty());
    let mut files = value(document, catalog, b"AF")?
        .map(Object::as_array)
        .transpose()?
        .is_some_and(|array| !array.is_empty());
    if let Some(names) = value(document, catalog, b"Names")? {
        if let Some(tree) = value(document, names.as_dict()?, b"EmbeddedFiles")? {
            let tree = tree.as_dict()?;
            if let Some(names) = value(document, tree, b"Names")? {
                let entries = names.as_array()?;
                if !entries.len().is_multiple_of(2) {
                    return Err("Incomplete attachment name pair".into());
                }
                files |= !entries.is_empty();
            }
            if !files
                && value(document, tree, b"Kids")?
                    .map(Object::as_array)
                    .transpose()?
                    .is_some_and(|a| !a.is_empty())
            {
                return Err("Nested attachment directory was not read".into());
            }
        }
    }
    let metadata = value(document, catalog, b"Metadata")?.is_some()
        || value(document, &document.trailer, b"Info")?
            .map(Object::as_dict)
            .transpose()?
            .is_some_and(|d| !d.is_empty());
    Ok((files || portfolio, metadata))
}

#[derive(Debug, PartialEq, Eq)]
pub struct FileReport {
    pub page_count: u32,
    /// Operation-specific JSON. Large binary outputs always use the sink.
    pub data: Vec<u8>,
}

impl FileReport {
    fn json(data: Vec<u8>) -> Result<Self> {
        Ok(Self {
            page_count: 0,
            data,
        })
    }
}

#[cfg(any(not(target_family = "wasm"), feature = "optimization"))]
fn is_for_print(slice: &str) -> bool {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Purpose {
        intent: Option<String>,
        layer_intent: Option<String>,
    }
    // The reader accepted these options, so they parse. If not, stay strict.
    serde_json::from_str::<Purpose>(slice).map_or(true, |purpose| {
        [purpose.intent, purpose.layer_intent].contains(&Some("print".into()))
    })
}

fn written_response(page_count: u32) -> FileReport {
    FileReport {
        page_count,
        data: Vec::new(),
    }
}

#[cfg(test)]
#[path = "viewer_session_tests.rs"]
mod viewer_session_tests;
