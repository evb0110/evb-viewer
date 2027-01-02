//! `evb-engine view` serves tiles and viewer data for one open document to the
//! desktop UI (D09 in `docs/gpui-migration.md`). Requests are JSON lines and
//! run one at a time. Each reply is a JSON header line whose `bytes` field
//! counts the payload bytes that follow it. The UI cancels stuck work by
//! killing the process, which also frees the prepared pages and every interned
//! appearance document. A DjVu document is served by [`djvu`] instead.
mod djvu;

use crate::{djvu_read::DjvuReadTask, system_fonts, Result};
use evb_native_support::{NativeError, NativeErrorCode, NativeErrorEnvelope};
use evb_pdf_page_ops::{
    evb_read_viewer_data, evb_read_viewer_slice_with_prefix, release_held_tile_pictures,
    release_prepared_tile_pages, FileOperation, FileReport, FileRequest, FileRequestIo,
    FileRequestRunner,
};
use evb_pdf_reader::pdf_source::{viewer::ViewerSourceSession, ByteSource};
use evb_scan_cleanup::content;
use scan_primitives::{BinaryImage, ComponentMap, GrayImage};
use serde::{Deserialize, Serialize};
use serde_json::{value::RawValue, Value};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    error::Error,
    fmt,
    fs::File,
    io::{self, BufRead, Read, Seek, SeekFrom, Write},
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc, OnceLock,
    },
    thread,
    time::{Duration, SystemTime},
};

/// A tile slice names an interned appearance document as `sha256:<hex>` in
/// place of its base64 text, which keeps large edits out of the tile key.
const INTERNED: &str = "sha256:";
/// Viewer data and slices are buffered so a failed read never sends a partial
/// payload. Larger replies are refused.
const MAX_READ_BYTES: usize = 256 << 20;
/// A picture too large for the page's cache stays decoded between tiles that
/// follow each other closely. Longer than any gap within one view's tiles.
const PICTURE_HOLD: Duration = Duration::from_millis(250);
/// Once no request has arrived for this long, release cached pages, decoded
/// pictures, work buffers and freed allocator pages back to the OS.
const IDLE_RELEASE: Duration = Duration::from_secs(5);

#[derive(Deserialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Request {
    Open {
        path: String,
        revision: String,
        /// Available memory at open. Older clients use the job protocol's default.
        memory_mb: Option<usize>,
        /// Fixed for this host, so the same scan keeps its detail after reopening.
        total_mb: Option<usize>,
        /// Sibling files an indirect DjVu document may read.
        #[serde(default)]
        components: Vec<djvu::ComponentGrant>,
    },
    Render {
        generation: u64,
        page: u32,
        matrix: [f64; 6],
        width: u32,
        height: u32,
        opaque: bool,
        /// A thumbnail, which must not displace a page the viewer draws.
        #[serde(default)]
        preview: bool,
        #[serde(default)]
        exact_placement: bool,
        #[serde(default)]
        exact_scans: bool,
        /// `[x, y, width, height]` around the tiles of this view still to be
        /// requested, in pixels from this tile's corner. A page that costs as
        /// much for a tile as for all of them draws them together.
        view: Option<[i32; 4]>,
        slice: Box<RawValue>,
    },
    /// Reads a page for the tiles to come, so that the first one finds it
    /// ready. Answered by a `Data` reply without data.
    Prepare {
        generation: u64,
        page: u32,
        slice: Box<RawValue>,
    },
    Read {
        generation: u64,
        operation: ViewerRead,
        page: Option<u32>,
        payload: Box<RawValue>,
    },
    Intern {
        digest: String,
        document: String,
    },
    DjvuRender(djvu::RenderRequest),
    DjvuRead {
        generation: u64,
        task: DjvuReadTask,
    },
    /// Draws the page of a `Render` or `DjvuRender`, and answers where its print lies.
    Measure {
        generation: u64,
        picture: Box<Request>,
    },
    /// Cancels queued requests and in-flight image bands at or below `generation`.
    Cancel {
        generation: u64,
    },
    Release,
    Close,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
enum ViewerRead {
    ReadViewerData,
    ReadViewerSlice,
}

#[derive(Serialize)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
enum Reply {
    Opened {
        #[serde(skip_serializing_if = "Option::is_none")]
        djvu: Option<djvu::Opened>,
    },
    Tile {
        generation: u64,
        width: u32,
        height: u32,
        /// The executor reused the prepared page instead of preparing one.
        reused: bool,
        /// The page draws a damaged picture. Its last rows are blank.
        partial: bool,
        /// Characters are missing until `FontsReady`.
        awaits_fonts: bool,
    },
    /// The installed fonts are listed. Answers no request, and comes at most once.
    FontsReady,
    Data {
        generation: u64,
        data: Option<Box<RawValue>>,
    },
    Interned {
        digest: String,
    },
    DjvuTile {
        generation: u64,
        #[serde(flatten)]
        tile: djvu::Tile,
    },
    Released,
    Closed,
    Error {
        generation: Option<u64>,
        code: String,
        message: String,
    },
}

#[derive(Serialize)]
struct Header {
    #[serde(flatten)]
    reply: Reply,
    bytes: usize,
}

/// Threads that a page on screen may use to compute its pictures, whatever its
/// format. The window stays smooth only if they leave it cores, and all of them
/// bring a scan of 25 megapixels only 7 ms sooner than half (108 and 115 ms).
///
/// The renderer still draws a dense PDF drawing in up to four strips at once.
/// On four cores, half of them made such a page a fifth slower.
///
/// Asked once: Linux reads several files for the answer, and each tile needs it.
pub fn cores() -> usize {
    static CORES: OnceLock<usize> = OnceLock::new();
    *CORES
        .get_or_init(|| thread::available_parallelism().map_or(1, |cores| cores.get().div_ceil(2)))
}

/// The executor's `renderPageTile` payload, with the session's revision.
#[derive(Serialize)]
struct TilePayload<'a> {
    width: u32,
    height: u32,
    opaque: bool,
    matrix: [f64; 6],
    revision: &'a str,
    preview: bool,
    exact_placement: bool,
    exact_scans: bool,
    prepare: bool,
    view: Option<[i32; 4]>,
    slice: &'a RawValue,
}

/// The file changed in place after `open`, so its revision is gone.
#[derive(Debug)]
struct Stale;

impl fmt::Display for Stale {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("The document changed on disk after it was opened")
    }
}

impl Error for Stale {}

/// The revision a session serves: an open handle and the length and
/// modification time it had at `open`.
struct Document {
    path: String,
    revision: String,
    file: File,
    len: u64,
    modified: SystemTime,
}

/// The open revision, refused once the file changed on disk.
fn current(document: Option<&Document>) -> Result<&Document> {
    let document = document
        .ok_or_else(|| NativeError::new(NativeErrorCode::InvalidRequest, "No document is open"))?;
    let metadata = document.file.metadata()?;
    if metadata.len() != document.len || metadata.modified()? != document.modified {
        return Err(Stale.into());
    }
    Ok(document)
}

struct ViewFileSource {
    file: File,
    len: u64,
}

impl ByteSource for ViewFileSource {
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        if offset
            .checked_add(buffer.len() as u64)
            .is_none_or(|end| end > self.len)
        {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let mut file = &self.file;
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(buffer)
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

#[derive(Default)]
struct View {
    document: Option<Document>,
    interned: HashMap<String, String>,
    pdf_reader: Option<ViewerSourceSession<ViewFileSource>>,
    djvu: Option<djvu::Session>,
    djvu_opens: u64,
    memory_mb: Option<usize>,
    total_mb: Option<usize>,
    cancelled_before: Arc<AtomicU64>,
    /// The prepared pages that asked for an installed font before the list was there.
    awaiting_fonts: RefCell<HashSet<u32>>,
}

impl View {
    fn document(&self) -> Result<&Document> {
        current(self.document.as_ref())
    }

    /// Persistent PDF viewer session for the open revision, lazily opened on
    /// first read, kept across cache releases so the next page reuses the xref
    /// index, page tree and bounded font cache, and dropped on open/close/panic.
    fn pdf_reader(&mut self) -> Result<&mut ViewerSourceSession<ViewFileSource>> {
        let document = current(self.document.as_ref())?;
        if self.pdf_reader.is_none() {
            let file = document.file.try_clone()?;
            let len = document.len;
            self.pdf_reader = Some(ViewerSourceSession::persistent(
                ViewFileSource { file, len },
                len,
            )?);
        }
        Ok(self.pdf_reader.as_mut().expect("pdf reader initialized"))
    }

    /// The executor's host for one tile request of up to `limit` bytes.
    fn tile_host(&self, generation: u64, limit: usize) -> Result<Host<'_>> {
        let cancelled = self.cancelled_before.clone();
        let images = crate::page::image_budget(self.memory_mb, self.total_mb, move || {
            generation < cancelled.load(Ordering::Acquire)
        })
        .with_cores(cores());
        let mut host = Host::new(self.document()?, &self.interned, limit, Some(images));
        host.pages_bytes = crate::page::image_cache_bytes(self.memory_mb.unwrap_or(2048));
        Ok(host)
    }

    /// Draws or prepares a page. One that stops half way may be kept too.
    fn draw(&self, host: &Host<'_>, page: u32, payload: &[u8]) -> Result<()> {
        let drawn = host.execute(FileOperation::RenderPageTile, &[page], payload);
        if system_fonts::ASKED_EARLY.swap(false, Ordering::Relaxed) {
            self.awaiting_fonts.borrow_mut().insert(page);
        }
        drawn.map(|_| ())
    }

    /// The open revision and its DjVu session.
    fn djvu(&mut self) -> Result<(&Document, &mut djvu::Session)> {
        let document = current(self.document.as_ref())?;
        let session = self.djvu.as_mut().ok_or_else(|| {
            NativeError::new(NativeErrorCode::InvalidRequest, "No DjVu document is open")
        })?;
        Ok((document, session))
    }

    /// Drops decoded pictures and large work buffers and returns freed allocator
    /// pages to the OS, keeping parsed document structure (`pdf_reader`, bounded
    /// to 2 MiB range cache + 2 MiB text fonts + 8 MiB object streams, and the
    /// DjVu directory index) and installed system fonts so the next page stays
    /// fast.
    fn release_caches(&mut self) {
        release_prepared_tile_pages();
        if let Some(session) = &mut self.djvu {
            session.release();
        }
        evb_native_support::allocator::trim_allocator();
    }

    /// Answers a request that panicked with the code `panic` and serves on. The reader thread
    /// still waits for input, so a panic that left [`serve`] would hang the process instead of
    /// ending it. What the request may have left half done is prepared again.
    fn respond_or_recover(&mut self, request: Request) -> Result<(Reply, Vec<u8>)> {
        catch_unwind(AssertUnwindSafe(|| self.respond(request))).unwrap_or_else(|payload| {
            self.pdf_reader = None;
            self.release_caches();
            let NativeErrorEnvelope { code, message } = NativeErrorEnvelope::from_panic(payload);
            Err(NativeError::new(code, message).into())
        })
    }

    fn respond(&mut self, request: Request) -> Result<(Reply, Vec<u8>)> {
        match request {
            Request::Open {
                path,
                revision,
                memory_mb,
                total_mb,
                components,
            } => {
                let file = File::open(&path)?;
                let metadata = file.metadata()?;
                let is_djvu = djvu::is_djvu(&file)?;
                let document = Document {
                    path,
                    revision,
                    len: metadata.len(),
                    modified: metadata.modified()?,
                    file,
                };
                // A refused open leaves the previous document serving.
                let djvu = if is_djvu {
                    Some(djvu::Session::open(
                        &document,
                        components,
                        self.djvu_opens + 1,
                    )?)
                } else if let Some(code) = djvu::rejected_download(&document.path, &document.file)?
                {
                    return Ok((
                        Reply::Error {
                            generation: None,
                            code: code.into(),
                            message: "The file does not contain a supported DjVu document".into(),
                        },
                        Vec::new(),
                    ));
                } else if components.is_empty() {
                    None
                } else {
                    return Err(NativeError::new(
                        NativeErrorCode::InvalidRequest,
                        "Only a DjVu document has components",
                    )
                    .into());
                };
                self.djvu_opens += u64::from(djvu.is_some());
                let (session, opened) = djvu.unzip();
                release_prepared_tile_pages();
                self.pdf_reader = None;
                self.djvu = session;
                self.memory_mb = memory_mb;
                self.total_mb = total_mb;
                self.document = Some(document);
                self.awaiting_fonts.borrow_mut().clear();
                Ok((Reply::Opened { djvu: opened }, Vec::new()))
            }
            Request::DjvuRender(request) => {
                let generation = request.generation;
                let cancelled = self.cancelled_before.clone();
                let (document, session) = self.djvu()?;
                let (tile, pixels) = session.render(document, &request, move || {
                    generation < cancelled.load(Ordering::Acquire)
                })?;
                Ok((Reply::DjvuTile { generation, tile }, pixels))
            }
            Request::Measure {
                generation,
                picture,
            } => {
                let (width, height) = match &*picture {
                    Request::Render { width, height, .. } => (*width, *height),
                    Request::DjvuRender(tile) => (tile.rect[2], tile.rect[3]),
                    _ => return Err("Only a page picture can be measured".into()),
                };
                let print = match self.respond(*picture)? {
                    (Reply::Tile { partial: true, .. }, _) => None,
                    (_, pixels) => print_margins(&pixels, width as usize, height as usize),
                };
                let data = Some(RawValue::from_string(serde_json::to_string(&print)?)?);
                Ok((Reply::Data { generation, data }, Vec::new()))
            }
            Request::DjvuRead { generation, task } => {
                let (document, session) = self.djvu()?;
                let data = RawValue::from_string(session.read(document, &task)?)?;
                Ok((
                    Reply::Data {
                        generation,
                        data: Some(data),
                    },
                    Vec::new(),
                ))
            }
            Request::Render {
                generation,
                page,
                matrix,
                width,
                height,
                opaque,
                preview,
                exact_placement,
                exact_scans,
                view,
                slice,
            } => {
                // The executor enforces the pixel limits before it writes.
                let size = (u64::from(width) * u64::from(height) * 4).try_into()?;
                let host = self.tile_host(generation, size)?;
                let payload = serde_json::to_vec(&TilePayload {
                    width,
                    height,
                    opaque,
                    matrix,
                    revision: &host.document.revision,
                    preview,
                    exact_placement,
                    exact_scans,
                    prepare: false,
                    view,
                    slice: &slice,
                })?;
                self.draw(&host, page, &payload)?;
                let pixels = host.sink.into_inner();
                if pixels.len() != size {
                    return Err("The tile does not cover its rectangle".into());
                }
                let reused = !host.expanded.get();
                let partial = host.partial.get();
                let awaits_fonts = self.awaiting_fonts.borrow().contains(&page);
                Ok((
                    Reply::Tile {
                        generation,
                        width,
                        height,
                        reused,
                        partial,
                        awaits_fonts,
                    },
                    pixels,
                ))
            }
            Request::Prepare {
                generation,
                page,
                slice,
            } => {
                let host = self.tile_host(generation, 0)?;
                let payload = serde_json::to_vec(&TilePayload {
                    width: 1,
                    height: 1,
                    opaque: true,
                    matrix: [1., 0., 0., 1., 0., 0.],
                    revision: &host.document.revision,
                    preview: false,
                    exact_placement: false,
                    exact_scans: false,
                    prepare: true,
                    view: None,
                    slice: &slice,
                })?;
                self.draw(&host, page, &payload)?;
                Ok((
                    Reply::Data {
                        generation,
                        data: None,
                    },
                    Vec::new(),
                ))
            }
            Request::Read {
                generation,
                operation,
                page,
                payload,
            } => {
                let tail = payload.get().as_bytes();
                let valid = match operation {
                    ViewerRead::ReadViewerData => page.is_none() && !tail.is_empty(),
                    ViewerRead::ReadViewerSlice => page.is_some_and(|p| p != 0) && !tail.is_empty(),
                };
                if !valid {
                    return Err("A read takes one source and no other input".into());
                }
                let session = self.pdf_reader()?;
                match operation {
                    ViewerRead::ReadViewerData => {
                        let result = evb_read_viewer_data(session, tail);
                        session.finish_request();
                        let bytes = result?;
                        let data = if bytes.is_empty() {
                            None
                        } else {
                            Some(RawValue::from_string(String::from_utf8(bytes)?)?)
                        };
                        Ok((Reply::Data { generation, data }, Vec::new()))
                    }
                    ViewerRead::ReadViewerSlice => {
                        let result = evb_read_viewer_slice_with_prefix(
                            session,
                            page.expect("checked above"),
                            tail,
                            0,
                        );
                        session.finish_request();
                        let bytes = result?;
                        if bytes.len() > MAX_READ_BYTES {
                            return Err(
                                io::Error::other("Unexpected view reply offset or size").into()
                            );
                        }
                        Ok((
                            Reply::Data {
                                generation,
                                data: None,
                            },
                            bytes,
                        ))
                    }
                }
            }
            Request::Intern { digest, document } => {
                if hex(&Sha256::digest(document.as_bytes())) != digest {
                    return Err(NativeError::new(
                        NativeErrorCode::InvalidRequest,
                        "The appearance document does not match its digest",
                    )
                    .into());
                }
                self.interned.insert(digest.clone(), document);
                Ok((Reply::Interned { digest }, Vec::new()))
            }
            Request::Release => {
                self.interned = HashMap::new();
                self.release_caches();
                Ok((Reply::Released, Vec::new()))
            }
            Request::Cancel { .. } => Ok((Reply::Released, Vec::new())),
            Request::Close => Ok((Reply::Closed, Vec::new())),
        }
    }
}

/// The paper beside the print of a page (left, top, right and bottom, as shares of the page), and
/// beside all its marks: the detector of Scan Cleanup takes a lone thin page number for a speck. An
/// empty page has its print at a point in the middle. None where it is not sure, as on a dark page.
fn print_margins(rgba: &[u8], width: usize, height: usize) -> Option<[[f64; 4]; 2]> {
    let gray: Vec<u8> = rgba
        .chunks_exact(4)
        .map(|p| ((5 * u32::from(p[0]) + 9 * u32::from(p[1]) + 2 * u32::from(p[2])) >> 4) as u8)
        .collect();
    let paper = *gray.clone().select_nth_unstable(gray.len() / 2).1;
    if paper < 128 {
        return None;
    }
    let image = GrayImage::from_vec(width, height, width, gray)?;
    let ink = BinaryImage::from_fn_parallel(width, height, |x, y| {
        u32::from(image.get(x, y)) * 5 < u32::from(paper) * 4
    });
    let (w, h) = (width as f64, height as f64);
    let mut print = [w / 2., h / 2., w / 2., h / 2.];
    if ink.count_black() > 0 {
        // The detector was tried with pages 512 pixels wide as sheets of six inches.
        let found = content::detect_content_and_margins(&image, w / 6., None, None).content?;
        let (right, bottom) = (w - found.x - found.width, h - found.y - found.height);
        print = [found.x, found.y, right, bottom];
    }
    let mut marks = print;
    for mark in ComponentMap::from_binary(&ink).components() {
        let (right, bottom) = (width - 1 - mark.right, height - 1 - mark.bottom);
        let beside = [mark.left, mark.top, right, bottom];
        // What reaches the edge is the border of a scan.
        if mark.area >= 4 && beside.iter().all(|paper| *paper >= 8) {
            marks = std::array::from_fn(|i| marks[i].min(beside[i] as f64));
        }
    }
    let shares = |[l, t, r, b]: [f64; 4]| [l / w, t / h, r / w, b / h].map(|v| v.clamp(0., 1.));
    Some([shares(print), shares(marks)])
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(64), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
}

/// Replaces interned references in a tile slice's appearance documents.
fn expand<'a>(options: &'a str, interned: &HashMap<String, String>) -> io::Result<Cow<'a, str>> {
    if !options.contains(INTERNED) {
        return Ok(Cow::Borrowed(options));
    }
    let mut slice: Value = serde_json::from_str(options)?;
    if let Some(documents) = slice
        .pointer_mut("/edits/documents")
        .and_then(Value::as_array_mut)
    {
        for document in documents {
            let Some(digest) = document
                .as_str()
                .and_then(|text| text.strip_prefix(INTERNED))
            else {
                continue;
            };
            let text = interned.get(digest).cloned().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "The slice names an appearance document that is not interned",
                )
            })?;
            *document = Value::String(text);
        }
    }
    Ok(Cow::Owned(serde_json::to_string(&slice)?))
}

/// One request's executor host: the session's revision as source 0 and a
/// bounded, strictly sequential reply buffer as the sink.
struct Host<'a> {
    document: &'a Document,
    interned: &'a HashMap<String, String>,
    sink: RefCell<Vec<u8>>,
    limit: usize,
    images: Option<evb_pdf_tile::ImageBudget>,
    pages_bytes: usize,
    expanded: Cell<bool>,
    partial: Cell<bool>,
}

impl<'a> Host<'a> {
    fn new(
        document: &'a Document,
        interned: &'a HashMap<String, String>,
        limit: usize,
        images: Option<evb_pdf_tile::ImageBudget>,
    ) -> Self {
        Self {
            document,
            interned,
            sink: RefCell::new(Vec::new()),
            limit,
            images,
            pages_bytes: 0,
            expanded: Cell::new(false),
            partial: Cell::new(false),
        }
    }

    fn execute(
        &self,
        operation: FileOperation,
        pages: &[u32],
        payload: &[u8],
    ) -> Result<FileReport> {
        FileRequestRunner::new(self).execute(FileRequest {
            operation,
            source_count: 1,
            after_page: 0,
            pages,
            payload,
        })
    }
}

impl FileRequestIo for &Host<'_> {
    fn tile_source(&self) -> Option<(&str, SystemTime)> {
        Some((&self.document.path, self.document.modified))
    }

    fn tile_pages_bytes(&self) -> usize {
        self.pages_bytes
    }

    fn holds_tile_picture(&self) -> bool {
        true
    }

    fn shows_partial_tile(&self) -> bool {
        self.partial.set(true);
        true
    }

    fn tile_image_budget(&self) -> evb_pdf_tile::ImageBudget {
        self.images.clone().unwrap_or_default()
    }

    fn tile_scan_file(&self) -> io::Result<File> {
        self.document.file.try_clone()
    }

    fn tile_slice<'s>(&self, options: &'s str) -> io::Result<Cow<'s, str>> {
        self.expanded.set(true);
        expand(options, self.interned)
    }

    fn source_len(&self, source: u32) -> io::Result<u64> {
        if source != 0 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(self.document.len)
    }

    fn source_read(&self, source: u32, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        if let Some(images) = &self.images {
            images.check().map_err(|_| io::ErrorKind::Interrupted)?;
        }
        let len = self.source_len(source)?;
        if offset
            .checked_add(buffer.len() as u64)
            .is_none_or(|end| end > len)
        {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let mut file = &self.document.file;
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(buffer)
    }

    fn sink_write(&self, offset: u64, bytes: &[u8]) -> io::Result<()> {
        let mut sink = self.sink.borrow_mut();
        if offset != sink.len() as u64 || self.limit - sink.len() < bytes.len() {
            return Err(io::Error::other("Unexpected view reply offset or size"));
        }
        if self.images.is_some() && sink.capacity() == 0 {
            sink.reserve_exact(self.limit);
        }
        sink.extend_from_slice(bytes);
        Ok(())
    }

    fn sink_take(&self, bytes: Vec<u8>) -> Option<Vec<u8>> {
        let mut sink = self.sink.borrow_mut();
        if !sink.is_empty() || bytes.len() > self.limit {
            return Some(bytes);
        }
        *sink = bytes;
        None
    }

    fn sink_read(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        let sink = self.sink.borrow();
        let start = usize::try_from(offset).map_err(|_| io::ErrorKind::UnexpectedEof)?;
        let bytes = start
            .checked_add(buffer.len())
            .and_then(|end| sink.get(start..end))
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        buffer.copy_from_slice(bytes);
        Ok(())
    }
}

enum Incoming {
    Request(
        std::result::Result<Request, String>,
        Option<mpsc::SyncSender<()>>,
    ),
    FontsListed,
    IoError(io::Error),
}

/// Serves requests from `input` until `close` or end of input.
pub fn serve(input: impl BufRead + Send, output: impl Write + Send) -> io::Result<()> {
    serve_with_idle_timeouts(input, output, PICTURE_HOLD, IDLE_RELEASE, || {}, || {})
}

fn cancelled_reply(generation: Option<u64>) -> (Reply, Vec<u8>) {
    (
        Reply::Error {
            generation,
            code: "cancelled".into(),
            message: "The request was cancelled".into(),
        },
        Vec::new(),
    )
}

#[doc(hidden)]
pub fn serve_with_idle_timeouts(
    input: impl BufRead + Send,
    output: impl Write + Send,
    picture_hold: Duration,
    idle_release: Duration,
    mut on_picture_release: impl FnMut(),
    mut on_idle_release: impl FnMut(),
) -> io::Result<()> {
    let mut view = View::default();
    let cancelled_before = view.cancelled_before.clone();
    let (tx, rx) = mpsc::channel::<Incoming>();
    // The font list must not keep the loop alive after the end of input.
    let tx = Arc::new(tx);
    let mut fonts_listed = Some({
        let tx = Arc::downgrade(&tx);
        move || drop(tx.upgrade().map(|tx| tx.send(Incoming::FontsListed)))
    });
    thread::scope(|scope| {
        let cancelled = &cancelled_before;
        scope.spawn(move || {
            for line in input.split(b'\n') {
                match line {
                    Ok(bytes) => match serde_json::from_slice::<Request>(&bytes) {
                        Ok(Request::Cancel { generation }) => {
                            cancelled.fetch_max(generation.saturating_add(1), Ordering::Release);
                        }
                        Ok(Request::Close) => {
                            let _ = tx.send(Incoming::Request(Ok(Request::Close), None));
                            break;
                        }
                        Ok(request @ Request::Open { .. }) => {
                            // Synchronize `open` before reading the next line so
                            // callers that mutate files after `open` observe the
                            // exact revision opened.
                            let (ack_tx, ack_rx) = mpsc::sync_channel(0);
                            if tx
                                .send(Incoming::Request(Ok(request), Some(ack_tx)))
                                .is_err()
                            {
                                break;
                            }
                            let _ = ack_rx.recv();
                        }
                        Ok(request) => {
                            if tx.send(Incoming::Request(Ok(request), None)).is_err() {
                                break;
                            }
                        }
                        Err(error) => {
                            if tx
                                .send(Incoming::Request(Err(error.to_string()), None))
                                .is_err()
                            {
                                break;
                            }
                        }
                    },
                    Err(error) => {
                        let _ = tx.send(Incoming::IoError(error));
                        break;
                    }
                }
            }
        });
        // Only the large tier fills four slots. With just two, writing
        // directly is faster on the wheel. Open supplies the host total.
        let (tx, replies) = mpsc::sync_channel::<(Reply, Vec<u8>, Option<mpsc::SyncSender<()>>)>(0);
        let mut direct = Some((io::BufWriter::with_capacity(1 << 16, output), replies));
        let mut writer = None;
        let mut send = |total_mb: Option<usize>, reply, payload: Vec<u8>, ack| {
            if let Some((mut output, replies)) = direct.take_if(|_| total_mb.unwrap_or(0) > 8192) {
                // No queued payloads. Open waits for its flush in either mode.
                writer = Some(scope.spawn(move || -> io::Result<()> {
                    for (reply, payload, ack) in replies {
                        // Interest can change while the preceding reply blocks.
                        let (reply, payload) = match reply {
                            Reply::Tile { generation, .. } | Reply::DjvuTile { generation, .. }
                                if generation < cancelled.load(Ordering::Acquire) =>
                            {
                                cancelled_reply(Some(generation))
                            }
                            _ => (reply, payload),
                        };
                        write_reply(&mut output, reply, &payload)?;
                        drop(ack);
                    }
                    Ok(())
                }));
            }
            if let Some((output, _)) = &mut direct {
                write_reply(output, reply, &payload)
            } else {
                tx.send((reply, payload, ack))
                    .map_err(|_| io::ErrorKind::BrokenPipe.into())
            }
        };
        let mut idle_pending = false;
        loop {
            let incoming = if !idle_pending {
                rx.recv().ok()
            } else {
                match rx.recv_timeout(picture_hold) {
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        release_held_tile_pictures();
                        on_picture_release();
                        match rx.recv_timeout(idle_release.saturating_sub(picture_hold)) {
                            Err(mpsc::RecvTimeoutError::Timeout) => {
                                view.release_caches();
                                on_idle_release();
                                rx.recv().ok()
                            }
                            incoming => incoming.ok(),
                        }
                    }
                    incoming => incoming.ok(),
                }
            };
            let Some(incoming) = incoming else { break };
            let (request, open_ack) = match incoming {
                Incoming::IoError(error) => return Err(error),
                Incoming::FontsListed => {
                    release_prepared_tile_pages();
                    view.awaiting_fonts.borrow_mut().clear();
                    send(view.total_mb, Reply::FontsReady, Vec::new(), None)?;
                    idle_pending = true;
                    continue;
                }
                Incoming::Request(request, ack) => (request, ack),
            };
            let generation = match &request {
                Ok(
                    Request::Render { generation, .. }
                    | Request::Prepare { generation, .. }
                    | Request::Read { generation, .. }
                    | Request::DjvuRead { generation, .. }
                    | Request::Measure { generation, .. },
                ) => Some(*generation),
                Ok(Request::DjvuRender(request)) => Some(request.generation),
                _ => None,
            };
            let close = matches!(request, Ok(Request::Close));
            let released = matches!(request, Ok(Request::Release));
            let cancelled =
                || generation.is_some_and(|id| id < cancelled_before.load(Ordering::Acquire));
            let reply = (!cancelled()).then(|| {
                request
                    .map_err(|error| NativeError::new(NativeErrorCode::InvalidRequest, error))
                    .map_err(Into::into)
                    .and_then(|request| view.respond_or_recover(request))
            });
            let (reply, payload) = match reply {
                Some(Ok(result)) => result,
                Some(Err(error)) if !cancelled() => {
                    let code = if error.is::<Stale>() {
                        "stale-revision".to_string()
                    } else {
                        NativeErrorEnvelope::from_error(error.as_ref())
                            .code
                            .to_string()
                    };
                    let message = error.to_string();
                    let reply = Reply::Error {
                        generation,
                        code,
                        message,
                    };
                    (reply, Vec::new())
                }
                _ => cancelled_reply(generation),
            };
            send(view.total_mb, reply, payload, open_ack)?;
            if !view.awaiting_fonts.borrow().is_empty() {
                fonts_listed.take().into_iter().for_each(system_fonts::list);
            }
            if close {
                break;
            }
            idle_pending = !released;
        }
        drop(tx);
        writer.map_or(Ok(()), |writer| writer.join().unwrap())
    })
}

fn write_reply(output: &mut impl Write, reply: Reply, payload: &[u8]) -> io::Result<()> {
    let bytes = payload.len();
    serde_json::to_writer(&mut *output, &Header { reply, bytes })?;
    output.write_all(b"\n")?;
    output.write_all(payload)?;
    output.flush()
}

#[cfg(test)]
#[test]
fn view_read_reuses_persistent_pdf_reader_session() {
    use std::path::Path;

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let pdf = root.join("tests/fixtures/pdf-raster/policy.pdf");
    let mut view = View::default();

    let (reply, _) = view
        .respond(Request::Open {
            path: pdf.to_string_lossy().into_owned(),
            revision: "rev-1".into(),
            memory_mb: Some(1024),
            total_mb: None,
            components: Vec::new(),
        })
        .unwrap();
    assert!(matches!(reply, Reply::Opened { .. }));
    assert!(view.pdf_reader.is_none());

    let query = |gen: u64| Request::Read {
        generation: gen,
        operation: ViewerRead::ReadViewerData,
        page: None,
        payload: RawValue::from_string(r#"{"kind":"document"}"#.into()).unwrap(),
    };

    let (r1, _) = view.respond(query(1)).unwrap();
    assert!(matches!(r1, Reply::Data { data: Some(_), .. }));
    let first_ptr = view
        .pdf_reader
        .as_ref()
        .expect("first read initializes persistent PDF reader") as *const _;

    let (r2, _) = view.respond(query(2)).unwrap();
    assert!(matches!(r2, Reply::Data { data: Some(_), .. }));
    let second_ptr = view
        .pdf_reader
        .as_ref()
        .expect("second read keeps persistent PDF reader") as *const _;
    assert_eq!(
        first_ptr, second_ptr,
        "repeated Request::Read must reuse the persistent ViewerSourceSession"
    );

    let (rel, _) = view.respond(Request::Release).unwrap();
    assert!(matches!(rel, Reply::Released));
    let after_release_ptr =
        view.pdf_reader
            .as_ref()
            .expect("release keeps parsed PDF structure and text font cache") as *const _;
    assert_eq!(
        first_ptr, after_release_ptr,
        "Request::Release must keep the persistent ViewerSourceSession for fast next-page reads"
    );

    let (reopened, _) = view
        .respond(Request::Open {
            path: pdf.to_string_lossy().into_owned(),
            revision: "rev-2".into(),
            memory_mb: Some(1024),
            total_mb: None,
            components: Vec::new(),
        })
        .unwrap();
    assert!(matches!(reopened, Reply::Opened { .. }));
    assert!(view.pdf_reader.is_none());
}

#[cfg(test)]
#[test]
fn djvu_render_cancels_cooperatively_on_live_view_session() {
    use std::path::Path;

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let djvu_path = root.join("tests/fixtures/djvu/sources/photo-art.djvu");
    let mut view = View::default();

    let (reply, _) = view
        .respond(Request::Open {
            path: djvu_path.to_string_lossy().into_owned(),
            revision: "rev-1".into(),
            memory_mb: Some(1024),
            total_mb: None,
            components: Vec::new(),
        })
        .unwrap();
    assert!(matches!(reply, Reply::Opened { djvu: Some(_) }));

    let make_render = |generation: u64| -> Request {
        serde_json::from_value(serde_json::json!({
            "djvuRender": {
                "generation": generation,
                "page": 1,
                "width": 64,
                "height": 48,
                "rotation": 0,
                "rect": [0, 0, 32, 24],
                "maxBytes": 32 * 24 * 4
            }
        }))
        .unwrap()
    };

    // Cancel generation 1: render must stop with Cancelled and leave the
    // session alive with nothing cached.
    view.cancelled_before.store(2, Ordering::Release);
    let cancelled = view.respond(make_render(1));
    assert!(
        cancelled
            .err()
            .and_then(|err| err.downcast::<evb_djvu::Error>().ok())
            .is_some_and(|err| matches!(*err, evb_djvu::Error::Cancelled)),
        "cancelled DjVu render must return evb_djvu::Error::Cancelled"
    );

    // Generation 2 succeeds cleanly on the same live session, with a single
    // decode (generation 1 neither cached nor decoded past cancellation).
    let (reply, pixels) = view.respond(make_render(2)).unwrap();
    let Reply::DjvuTile {
        generation: 2,
        tile,
    } = reply
    else {
        panic!("expected DjvuTile for generation 2");
    };
    assert!(tile.present);
    assert_eq!(serde_json::to_value(&tile.counters).unwrap()["decodes"], 1);
    assert_eq!(pixels.len(), 32 * 24 * 4);
}

#[cfg(test)]
#[test]
fn a_reply_takes_a_whole_picture_and_is_written_in_strips_otherwise() {
    let pdf = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/pdf-raster/policy.pdf");
    let mut view = View::default();
    view.respond(Request::Open {
        path: pdf.to_string_lossy().into_owned(),
        revision: "rev-1".into(),
        memory_mb: Some(1024),
        total_mb: None,
        components: Vec::new(),
    })
    .unwrap();

    let picture = vec![1, 2, 3, 4];
    let address = picture.as_ptr();
    let host = view.tile_host(1, 4).unwrap();
    assert_eq!((&host).sink_take(picture), None);
    let taken = host.sink.into_inner();
    assert_eq!(
        (taken.as_slice(), taken.as_ptr()),
        (&[1, 2, 3, 4][..], address)
    );

    let host = view.tile_host(1, 3).unwrap();
    assert_eq!((&host).sink_take(taken.clone()), Some(taken.clone()));
    assert!((&host).sink_write(0, &taken).is_err());

    let host = view.tile_host(1, 8).unwrap();
    (&host).sink_write(0, &[9; 4]).unwrap();
    assert_eq!((&host).sink_take(taken.clone()), Some(taken.clone()));
    (&host).sink_write(4, &taken).unwrap();
    assert_eq!(host.sink.into_inner(), [9, 9, 9, 9, 1, 2, 3, 4]);

    // 3000 x 3000 is more than the rasterizer draws at once, half of it is not.
    let mut draw = |top: u32, height: u32| {
        let request = format!(
            r#"{{"render":{{"generation":1,"page":1,"matrix":[5,0,0,-5,0,{}],"width":3000,"height":{height},"opaque":true,"preview":false,"slice":{{"intent":"display"}}}}}}"#,
            3000 - i64::from(top)
        );
        view.respond(serde_json::from_str(&request).unwrap())
            .unwrap()
            .1
    };
    let strips = draw(0, 3000);
    assert!(strips.iter().any(|&byte| byte != 255));
    assert!(strips == [draw(0, 1500), draw(1500, 1500)].concat());
}
