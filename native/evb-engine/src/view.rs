//! `evb-engine view` serves tiles and viewer data for one open document to the
//! desktop UI (D09 in `docs/gpui-migration.md`). Requests are JSON lines and
//! run one at a time. Each reply is a JSON header line whose `bytes` field
//! counts the payload bytes that follow it. The UI cancels stuck work by
//! killing the process, which also frees the prepared pages and every interned
//! appearance document. A DjVu document is served by [`djvu`] instead.
mod djvu;

use crate::{djvu_read::DjvuReadTask, Result};
use evb_native_support::{NativeError, NativeErrorCode, NativeErrorEnvelope};
use evb_pdf_page_ops::{
    evb_read_viewer_data, evb_read_viewer_slice_with_prefix, held_tile_picture_bytes,
    release_held_tile_pictures, release_held_tile_pictures_except, release_prepared_tile_pages,
    release_view_tile_pictures, FileOperation, FileReport, FileRequest, FileRequestIo,
    FileRequestRunner,
};
use evb_pdf_reader::pdf_source::{viewer::ViewerSourceSession, ByteSource};
use serde::{Deserialize, Serialize};
use serde_json::{value::RawValue, Value};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    collections::HashMap,
    error::Error,
    fmt,
    fs::File,
    io::{self, BufRead, Read, Seek, SeekFrom, Write},
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

/// A tile slice names an interned appearance document as `sha256:<hex>` in
/// place of its base64 text, which keeps large edits out of the tile key.
const INTERNED: &str = "sha256:";
/// Viewer data and slices are buffered so a failed read never sends a partial
/// payload. Larger replies are refused.
const MAX_READ_BYTES: usize = 256 << 20;
/// Rendered viewport pictures stay decoded across one view's run of tiles,
/// then drop quickly once the run finishes (a zoom step never reuses them).
const VIEW_HOLD: Duration = Duration::from_millis(250);
/// While an oversized decoded picture is kept warm for zoom on the visible
/// page, poll host free memory at this interval so pressure drops it promptly.
const PRESSURE_POLL: Duration = Duration::from_secs(2);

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
        /// Offscreen read-ahead tile, which must not displace the oversized
        /// picture held for the visible page.
        #[serde(default)]
        ahead: bool,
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
    /// Cancels queued requests and in-flight image bands at or below `generation`.
    Cancel {
        generation: u64,
    },
    /// Drops held oversized pictures on every page except `keep_page` (or all
    /// pages when `None`). Fire-and-forget: sends no reply.
    ReleasePicture {
        #[serde(default)]
        keep_page: Option<u32>,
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
    },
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

/// The executor's `renderPageTile` payload, with the session's revision.
#[derive(Serialize)]
struct TilePayload<'a> {
    width: u32,
    height: u32,
    opaque: bool,
    matrix: [f64; 6],
    revision: &'a str,
    preview: bool,
    ahead: bool,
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
    cancelled_before: Arc<AtomicU64>,
}

impl View {
    fn document(&self) -> Result<&Document> {
        current(self.document.as_ref())
    }

    /// Persistent PDF viewer session for the open revision, lazily opened on
    /// first read and dropped on open/release/close so repeated text, structure,
    /// annotation and slice reads reuse the xref index, page tree and font cache.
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
        let images = crate::page::image_budget(self.memory_mb, move || {
            generation < cancelled.load(Ordering::Acquire)
        });
        let mut host = Host::new(self.document()?, &self.interned, limit, Some(images));
        host.pages_bytes = crate::page::image_cache_bytes(self.memory_mb.unwrap_or(2048));
        Ok(host)
    }

    /// The open revision and its DjVu session.
    fn djvu(&mut self) -> Result<(&Document, &mut djvu::Session)> {
        let document = current(self.document.as_ref())?;
        let session = self.djvu.as_mut().ok_or_else(|| {
            NativeError::new(NativeErrorCode::InvalidRequest, "No DjVu document is open")
        })?;
        Ok((document, session))
    }

    /// Answers a request that panicked with the code `panic` and serves on. The reader thread
    /// still waits for input, so a panic that left [`serve`] would hang the process instead of
    /// ending it. What the request may have left half done is prepared again.
    fn respond_or_recover(&mut self, request: Request) -> Result<(Reply, Vec<u8>)> {
        catch_unwind(AssertUnwindSafe(|| self.respond(request))).unwrap_or_else(|payload| {
            release_prepared_tile_pages();
            self.pdf_reader = None;
            if let Some(session) = &mut self.djvu {
                session.release();
            }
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
                self.document = Some(document);
                Ok((Reply::Opened { djvu: opened }, Vec::new()))
            }
            Request::DjvuRender(request) => {
                let (document, session) = self.djvu()?;
                let (tile, pixels) = session.render(document, &request)?;
                let generation = request.generation;
                Ok((Reply::DjvuTile { generation, tile }, pixels))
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
                ahead,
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
                    ahead,
                    prepare: false,
                    view,
                    slice: &slice,
                })?;
                host.execute(FileOperation::RenderPageTile, &[page], payload.as_slice())?;
                let pixels = host.sink.into_inner();
                if pixels.len() != size {
                    return Err("The tile does not cover its rectangle".into());
                }
                let reused = !host.expanded.get();
                let partial = host.partial.get();
                Ok((
                    Reply::Tile {
                        generation,
                        width,
                        height,
                        reused,
                        partial,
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
                    ahead: false,
                    prepare: true,
                    view: None,
                    slice: &slice,
                })?;
                host.execute(FileOperation::RenderPageTile, &[page], payload.as_slice())?;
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
                release_prepared_tile_pages();
                self.pdf_reader = None;
                self.interned.clear();
                if let Some(session) = &mut self.djvu {
                    session.release();
                }
                Ok((Reply::Released, Vec::new()))
            }
            Request::Cancel { .. } | Request::ReleasePicture { .. } => {
                Ok((Reply::Released, Vec::new()))
            }
            Request::Close => Ok((Reply::Closed, Vec::new())),
        }
    }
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
    IoError(io::Error),
}

/// Checks whether the host is below the section 5.5 free-memory reserve.
/// On Linux `/proc/meminfo` is read without extra dependencies; on macOS and
/// Windows the desktop process owns memory pressure checks and sends
/// `Request::ReleasePicture`.
fn host_under_memory_pressure(memory_mb: usize) -> bool {
    #[cfg(target_os = "linux")]
    {
        let Ok(text) = std::fs::read_to_string("/proc/meminfo") else {
            return false;
        };
        let line = text
            .lines()
            .find(|line| line.starts_with("MemAvailable:"))
            .or_else(|| text.lines().find(|line| line.starts_with("MemFree:")));
        let Some(kib) = line
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|value| value.parse::<u64>().ok())
        else {
            return false;
        };
        kib.saturating_mul(1024) < crate::page::free_reserve_bytes(memory_mb)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = memory_mb;
        false
    }
}

/// Idle retention policy for tests of the two-stage hold and pressure release.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct IdlePolicy {
    pub view_hold: Duration,
    pub picture_hold: Option<Duration>,
    pub pressure_poll: Duration,
    /// Optional override for the held oversized picture byte ceiling (defaults
    /// to `page::held_picture_bytes(memory_mb)`).
    pub held_limit: Option<usize>,
}

impl Default for IdlePolicy {
    fn default() -> Self {
        Self {
            view_hold: VIEW_HOLD,
            picture_hold: None,
            pressure_poll: PRESSURE_POLL,
            held_limit: None,
        }
    }
}

/// Serves requests from `input` until `close` or end of input.
pub fn serve(input: impl BufRead + Send, output: impl Write) -> io::Result<()> {
    serve_with_idle_policy(
        input,
        output,
        IdlePolicy::default(),
        host_under_memory_pressure,
        || {},
    )
}

#[doc(hidden)]
pub fn serve_with_idle_hook(
    input: impl BufRead + Send,
    output: impl Write,
    on_idle_release: impl FnMut(),
) -> io::Result<()> {
    serve_with_idle_policy(
        input,
        output,
        IdlePolicy::default(),
        host_under_memory_pressure,
        on_idle_release,
    )
}

#[doc(hidden)]
pub fn serve_with_idle_policy(
    input: impl BufRead + Send,
    output: impl Write,
    policy: IdlePolicy,
    mut under_pressure: impl FnMut(usize) -> bool,
    mut on_idle_release: impl FnMut(),
) -> io::Result<()> {
    let mut output = io::BufWriter::with_capacity(1 << 16, output);
    let mut view = View::default();
    let cancelled_before = view.cancelled_before.clone();
    let (tx, rx) = mpsc::channel::<Incoming>();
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
        let mut view_dirty = false;
        let mut held_since: Option<Instant> = None;
        loop {
            let memory_mb = view.memory_mb.unwrap_or(2048);
            let cache_limit = crate::page::image_cache_bytes(memory_mb);
            let held_limit = policy
                .held_limit
                .unwrap_or_else(|| crate::page::held_picture_bytes(memory_mb));
            let picture_hold = policy
                .picture_hold
                .unwrap_or_else(|| crate::page::picture_hold_duration(memory_mb));
            let incoming = if view_dirty {
                match rx.recv_timeout(policy.view_hold) {
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        release_view_tile_pictures();
                        view_dirty = false;
                        let held_bytes = held_tile_picture_bytes();
                        if held_bytes > held_limit || under_pressure(memory_mb) {
                            release_held_tile_pictures();
                            held_since = None;
                            on_idle_release();
                        } else if held_bytes > cache_limit {
                            held_since.get_or_insert_with(Instant::now);
                        } else {
                            held_since = None;
                            on_idle_release();
                        }
                        continue;
                    }
                    incoming => incoming.ok(),
                }
            } else if let Some(since) = held_since {
                let left = picture_hold.saturating_sub(since.elapsed());
                if left.is_zero() || under_pressure(memory_mb) {
                    release_held_tile_pictures();
                    held_since = None;
                    on_idle_release();
                    continue;
                }
                match rx.recv_timeout(left.min(policy.pressure_poll)) {
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if since.elapsed() >= picture_hold
                            || under_pressure(memory_mb)
                            || held_tile_picture_bytes() <= cache_limit
                        {
                            release_held_tile_pictures();
                            held_since = None;
                            on_idle_release();
                        }
                        continue;
                    }
                    incoming => incoming.ok(),
                }
            } else {
                rx.recv().ok()
            };
            let Some(incoming) = incoming else { break };
            let (request, open_ack) = match incoming {
                Incoming::IoError(error) => return Err(error),
                Incoming::Request(request, ack) => (request, ack),
            };
            if let Ok(Request::ReleasePicture { keep_page }) = request {
                release_held_tile_pictures_except(keep_page);
                if held_tile_picture_bytes() <= cache_limit {
                    held_since = None;
                }
                continue;
            }
            let generation = match &request {
                Ok(
                    Request::Render { generation, .. }
                    | Request::Prepare { generation, .. }
                    | Request::Read { generation, .. }
                    | Request::DjvuRead { generation, .. },
                ) => Some(*generation),
                Ok(Request::DjvuRender(request)) => Some(request.generation),
                _ => None,
            };
            let render_kind = match &request {
                Ok(Request::Render { preview, ahead, .. }) => Some((*preview, *ahead)),
                _ => None,
            };
            let resets_hold = matches!(request, Ok(Request::Open { .. } | Request::Release));
            let close = matches!(request, Ok(Request::Close));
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
                _ => (
                    Reply::Error {
                        generation,
                        code: "cancelled".into(),
                        message: "The request was cancelled".into(),
                    },
                    Vec::new(),
                ),
            };
            if resets_hold {
                view_dirty = false;
                held_since = None;
            } else if let Some((preview, ahead)) = render_kind {
                view_dirty = true;
                if !preview && !ahead {
                    let memory_mb = view.memory_mb.unwrap_or(2048);
                    let cache_limit = crate::page::image_cache_bytes(memory_mb);
                    if held_tile_picture_bytes() > cache_limit {
                        held_since = Some(Instant::now());
                    } else {
                        held_since = None;
                    }
                }
            }
            serde_json::to_writer(
                &mut output,
                &Header {
                    reply,
                    bytes: payload.len(),
                },
            )?;
            output.write_all(b"\n")?;
            output.write_all(&payload)?;
            output.flush()?;
            drop(open_ack);
            if close {
                break;
            }
        }
        Ok(())
    })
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
    assert!(view.pdf_reader.is_none());
}
