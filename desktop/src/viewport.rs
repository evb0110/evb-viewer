//! The shared viewport: one window reads a PDF or DjVu in single or continuous
//! mode with fit, zoom, jump and rotation. The planner (`layout`) places
//! pages, `tiles` decides what to request and keep, the ledger bounds the
//! bytes, and this view paints the tiles as GPUI images kept across paints.
//! The engine renders document pixels (D09, D10). The M08 selection layer
//! paints translucent overlays and supplies the visible page text to AccessKit.
//!
//! `--log LOG` writes one JSON line per event for the lanes: input, each
//! raster rest (every wanted tile painted, no tile in flight) with page boxes
//! in window device pixels and the matrix the engine rendered them at, and
//! text readiness separately, plus the ledger after a close. `--script STEPS` drives the viewer without
//! any input (the hidden macOS lane and the W10 spike), and `--cycles N`
//! runs the G09 open, jump, close cycles the same way.
mod editor;
use crate::{
    djvu,
    engine::{self, Error, Reply},
    field, history,
    layout::{
        self, Anchor, Geometry, LayoutInput, PageBox, Scroll, fit_height_scale, fit_width_scale,
        page_transform, pixel_grid, read_edge_hold, step_zoom,
    },
    ledger::{Ledger, Policy},
    pilot_edit::PilotEdit,
    selection::layer::{Layer, PageData, Placement},
    session::{Session, TileRequest},
    tiles::{self, Delivery, TileKey, Tiles},
    viewport_djvu::{self, Djvu},
};
use futures::{StreamExt, channel::mpsc as channel};
use gpui::{
    Bounds, BoxShadow, ClickEvent, ClipboardItem, Context, Corners, FocusHandle, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels,
    Render, RenderImage, Role, ScrollEvent, SharedString, Styled, Task, Window, canvas, div, fill,
    hsla, point, prelude::*, px, rgb, size,
};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    fs::{self, File},
    io::Write,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

/// Toolbar height in logical pixels: whole device pixels at 1, 1.25, 1.5
/// and 2, so the page area starts on the device grid.
const TOOLBAR: f32 = 40.0;
/// Commands that zoom with the wheel wait this long after the last notch
/// before they request tiles at the new scale (the Electron gesture grace).
const ZOOM_GRACE: Duration = Duration::from_millis(180);
const WHEEL_ZOOM_SENSITIVITY: f64 = 0.0016;
/// Command-wheel zoom on macOS steps faster (#2510).
const COMMAND_WHEEL_ZOOM_GAIN: f64 = 2.5;
const LINE: f32 = 20.0;
/// The toolbar's children in order; the named ones are controls.
const TOOLBAR_CHILDREN: [&str; 11] = [
    "zoom-out",
    "",
    "zoom-in",
    "fit-width",
    "fit-page",
    "rotate-ccw",
    "rotate-cw",
    "mode",
    "",
    "",
    "",
];
const ARROW_STEP: f64 = 40.0;

#[derive(Clone, Debug)]
pub struct Options {
    pub file: Option<PathBuf>,
    pub tile: u32,
    pub log: Option<PathBuf>,
    pub cycles: Option<u32>,
    /// Steps taken one after another, each once the last has come to rest.
    pub script: Vec<Step>,
    /// Pause at each rest of a script, for an external capture.
    pub pause: Duration,
    /// A slice with live edits sent with every tile (P07E).
    pub edits: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Zoom {
    FitWidth,
    FitHeight,
    Manual(f64),
}

enum Status {
    Empty,
    Opening,
    Open,
    Failed(String),
}

struct Document {
    id: u64,
    name: String,
    revision: Arc<str>,
    pages: Vec<PageBox>,
    session: Session,
    text: Layer,
    tiles: Tiles<Arc<RenderImage>>,
    source: Source,
    appearance: u64,
    edits: Option<PilotEdit>,
    changed_pages: std::collections::BTreeMap<u32, (Value, u64)>,
    _pump: Task<()>,
    /// Keeps the store's working revision readable while the view shows it.
    working: Option<crate::store::lease::ReadLease>,
}

impl Document {
    fn appearance_on(&self, page: u32) -> u64 {
        self.changed_pages
            .get(&page)
            .map_or(self.appearance, |(_, digest)| *digest)
    }

    fn set_edits(&mut self, edits: PilotEdit) {
        self.edits = Some(edits);
        self.refresh_slices();
    }

    fn refresh_slices(&mut self) {
        self.changed_pages = self
            .edits
            .iter()
            .flat_map(PilotEdit::displays)
            .map(|(page, slice)| {
                let digest = tiles::digest(slice.to_string().as_bytes());
                (page, (slice, digest))
            })
            .collect();
    }

    fn upload(
        &mut self,
        generation: u64,
        width: u32,
        height: u32,
        pixels: Vec<u8>,
        ledger: &mut Ledger,
    ) -> Result<(), Error> {
        match self.tiles.delivered(generation, true, ledger) {
            Delivery::Ready(key) if key.rect[2] == width && key.rect[3] == height => {
                let buffer =
                    image::RgbaImage::from_raw(width, height, pixels).ok_or_else(|| {
                        Error::new("protocol", "a tile payload does not match its size")
                    })?;
                let image = Arc::new(RenderImage::new([image::Frame::new(buffer)]));
                self.tiles.uploaded(&key, image);
                Ok(())
            }
            Delivery::Ready(_) => Err(Error::new(
                "protocol",
                "a tile does not have the requested size",
            )),
            Delivery::Stale => Ok(()),
            Delivery::Unexpected => Err(Error::new("protocol", "a tile answers no request")),
        }
    }
}

enum Source {
    Pdf(Value),
    Djvu(Djvu),
}

impl Source {
    fn unavailable(&self, page: usize) -> bool {
        matches!(self, Self::Djvu(view) if view.unavailable(page as u32))
    }
}

pub struct Opened {
    path: PathBuf,
    revision: String,
    pages: Vec<PageBox>,
    session: Session,
    source: Source,
}

impl Opened {
    pub fn open(path: PathBuf, edits: Option<PathBuf>) -> Result<Self, Error> {
        // Pin the session to the length and modification time at open.
        // The engine fences its open handle on the same pair.
        let revision = engine::file_revision(&path)?;
        let (source, pages, session) = if djvu::is_djvu(&path) {
            if edits.is_some() {
                return Err(Error::new("edits", "Edits require a PDF"));
            }
            let opened = djvu::open(path.clone(), revision.clone(), Duration::from_secs(60))?;
            let (view, pages) = Djvu::new(opened.document)?;
            (Source::Djvu(view), pages, opened.session)
        } else {
            let slice = match edits {
                None => json!({"intent": "display"}),
                Some(file) => {
                    let bytes = fs::read(file).map_err(|error| Error::new("edits", error))?;
                    serde_json::from_slice(&bytes).map_err(|error| Error::new("edits", error))?
                }
            };
            let sizes = engine::read_page_sizes(&path)?;
            let pages = sizes
                .pages
                .iter()
                .map(|page| PageBox {
                    view_box: [
                        page.x_points,
                        page.y_points,
                        page.x_points + page.width_points,
                        page.y_points + page.height_points,
                    ],
                    rotation: layout::quarter(page.rotation),
                    user_unit: page.user_unit,
                })
                .collect();
            let session = Session::open(path.clone(), revision.clone())?;
            (Source::Pdf(slice), pages, session)
        };
        Ok(Self {
            path,
            revision,
            pages,
            session,
            source,
        })
    }
}

/// One page as this frame paints it.
struct Placed {
    page: usize,
    /// Top-left in viewport device pixels.
    origin: (i64, i64),
    raster: (u32, u32),
    scale: f64,
    rotation: u16,
}

/// What the canvas paints this frame, in window logical pixels.
#[derive(Default)]
struct Frame {
    /// The committed page scale: the page shadow scales with it (#2516).
    zoom: f32,
    pages: Vec<Bounds<Pixels>>,
    images: Vec<(Bounds<Pixels>, Arc<RenderImage>, Option<TileKey>)>,
}

/// One scripted command. The script stands in for a user where no input
/// may be sent; it goes through the same paths as the keys and buttons.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Jump(usize),
    Zoom(f64),
    FitWidth,
    FitPage,
    Rotate,
    Continuous(bool),
    Close,
    Open,
    /// Waits for quiescence, then logs a G09 cycle mark for the sampler.
    Cycle(u32),
}

impl Step {
    pub fn parse(text: &str) -> Option<Self> {
        let (name, value) = text.split_once(':').unwrap_or((text, ""));
        Some(match name {
            "jump" => Self::Jump(value.parse().ok()?),
            "zoom" => Self::Zoom(value.parse().ok()?),
            "fit-width" => Self::FitWidth,
            "fit-page" => Self::FitPage,
            "rotate" => Self::Rotate,
            "continuous" => Self::Continuous(true),
            "single" => Self::Continuous(false),
            "close" => Self::Close,
            "open" => Self::Open,
            _ => return None,
        })
    }

    /// G09: open, jump, close, `count` times, with a quiet mark after each.
    pub fn cycles(count: u32) -> Vec<Self> {
        (1..=count)
            .flat_map(|cycle| {
                let opened = if cycle == 1 { None } else { Some(Self::Open) };
                opened.into_iter().chain([
                    Self::Jump(cycle as usize * 3),
                    Self::Close,
                    Self::Cycle(cycle),
                ])
            })
            .collect()
    }
}

pub struct Viewer {
    editor: editor::Editor,
    focus: FocusHandle,
    options: Options,
    ledger: Ledger,
    document: Option<Document>,
    /// Tiles of closed documents still draining out of the renderer.
    closing: Vec<Tiles<Arc<RenderImage>>>,
    status: Status,
    continuous: bool,
    zoom: Zoom,
    rotation: u16,
    scroll: Scroll,
    /// The page the indicator shows; in single mode the page shown.
    page: usize,
    /// The geometry of the last frame, the source of every anchor.
    geometry: Option<Geometry>,
    viewport: (f64, f64),
    scale_factor: f32,
    /// Window origin of the page area, logical.
    origin: (f32, f32),
    generation: u64,
    planned: Vec<TileKey>,
    zoom_settles: Option<Instant>,
    entry: String,
    log: Option<File>,
    started: Instant,
    last_input: Instant,
    rested: bool,
    next_document: u64,
    script: std::collections::VecDeque<Step>,
    /// A script step is pending: wait for its rest or drain.
    stepping: bool,
    /// Toolbar controls in window logical pixels, for the lanes' pointer.
    buttons: Vec<Bounds<Pixels>>,
    /// The last frame gave bytes back: refused tiles may fit now.
    released: bool,
}

impl Viewer {
    pub fn new(
        options: Options,
        initial: Option<Result<Opened, Error>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let log = options
            .log
            .as_ref()
            .and_then(|path| File::create(path).ok());
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |viewer, cx| viewer.may_close(true, window, cx))
                .unwrap_or(true)
        });
        let mut viewer = Self {
            editor: editor::Editor::default(),
            focus,
            options: options.clone(),
            ledger: Ledger::new(Policy::CONSTRAINED),
            document: None,
            closing: Vec::new(),
            status: Status::Empty,
            continuous: true,
            zoom: Zoom::FitWidth,
            rotation: 0,
            scroll: Scroll::default(),
            page: 1,
            geometry: None,
            viewport: (0.0, 0.0),
            scale_factor: window.scale_factor(),
            origin: (0.0, TOOLBAR),
            generation: 0,
            planned: Vec::new(),
            zoom_settles: None,
            entry: String::new(),
            log,
            started: Instant::now(),
            last_input: Instant::now(),
            rested: false,
            next_document: 0,
            script: options.script.iter().copied().collect(),
            stepping: false,
            buttons: Vec::new(),
            released: false,
        };
        viewer.record(
            json!({"event": "start", "tile": viewer.options.tile, "policy": {
            "cpuBytes": viewer.ledger.policy.cpu_bytes, "gpuBytes": viewer.ledger.policy.gpu_bytes,
            "inFlight": viewer.ledger.policy.in_flight}}),
        );
        if let Some(result) = initial {
            viewer.next_document += 1;
            viewer.opened(viewer.next_document, result, cx);
        } else if let Some(file) = viewer.options.file.clone() {
            viewer.open(file, cx);
        }
        if viewer.log.is_some() {
            // Lanes only: a step that never comes to rest is logged with the
            // state that holds it, instead of a silent timeout.
            cx.spawn(async move |this, cx| {
                let mut logged = None;
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    let alive = this.update(cx, |viewer, cx| {
                        let stalled = !viewer.rested
                            && viewer.document.is_some()
                            && viewer.last_input.elapsed() > Duration::from_secs(4);
                        if stalled && logged != Some(viewer.last_input) {
                            logged = Some(viewer.last_input);
                            let line = viewer.stall_json();
                            viewer.record(line);
                            cx.notify();
                        }
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            })
            .detach();
        }
        viewer
    }

    fn stall_json(&self) -> Value {
        let tiles = self.document.as_ref().map(|document| &document.tiles);
        json!({
            "event": "stall",
            "page": self.page,
            "planned": self.planned.len(),
            "missing": tiles.map(Tiles::missing),
            "inFlight": tiles.map(|tiles| tiles.in_flight_len()),
            "draining": tiles.map(Tiles::draining),
            "tiles": tiles.map(Tiles::len),
            "atRest": tiles.map(Tiles::at_rest),
            "counts": tiles.map(|tiles| format!("{:?}", tiles.counts)),
            "states": tiles.map(Tiles::state_counts),
            "ledger": self.ledger_json(),
            "settling": self.zoom_settles.is_some(),
        })
    }

    fn record(&mut self, mut line: Value) {
        let Some(log) = &mut self.log else {
            return;
        };
        line["t"] = json!((self.started.elapsed().as_secs_f64() * 1e5).round() / 100.0);
        let _ = writeln!(log, "{line}");
    }

    fn input(&mut self, kind: &str, detail: Value) {
        self.last_input = Instant::now();
        self.rested = false;
        self.record(json!({"event": "input", "kind": kind, "detail": detail}));
    }

    fn open(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.close(cx);
        self.status = Status::Opening;
        self.next_document += 1;
        let id = self.next_document;
        let edits = self.options.edits.clone();
        let task = cx
            .background_executor()
            .spawn(async move { Opened::open(path, edits) });
        cx.spawn(async move |this, cx| {
            let opened = task.await;
            let _ = this.update(cx, |viewer, cx| viewer.opened(id, opened, cx));
        })
        .detach();
        cx.notify();
    }

    fn opened(&mut self, id: u64, opened: Result<Opened, Error>, cx: &mut Context<Self>) {
        if id != self.next_document {
            return;
        }
        let Opened {
            path,
            revision,
            pages,
            mut session,
            source,
        } = match opened {
            Ok(opened) => opened,
            Err(error) => {
                self.record(json!({"event": "open-failed", "error": error.to_string()}));
                self.status = Status::Failed(error.to_string());
                cx.notify();
                return;
            }
        };
        let pump = match session.take_replies() {
            Some(replies) => self.pump(id, replies, cx),
            None => Task::ready(()),
        };
        let appearance = match &source {
            Source::Pdf(slice) => tiles::digest(slice.to_string().as_bytes()),
            Source::Djvu(_) => 0,
        };
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.record(
            json!({"event": "opened", "document": id, "name": name, "pages": pages.len(),
            "pid": session.process_id(), "edits": self.options.edits.is_some()}),
        );
        let edits = (matches!(source, Source::Pdf(_))
            && self.options.edits.is_none()
            && self.options.script.is_empty())
        .then(|| PilotEdit::new(path));
        self.document = Some(Document {
            id,
            name,
            revision: revision.into(),
            pages,
            session,
            tiles: Tiles::default(),
            source,
            text: Layer::default(),
            appearance,
            edits,
            changed_pages: Default::default(),
            _pump: pump,
            working: None,
        });
        self.status = Status::Open;
        self.page = 1;
        self.geometry = None;
        self.rested = false;
        self.last_input = Instant::now();
        cx.notify();
    }

    /// Moves replies from the session's reader thread to this view without
    /// blocking the UI thread or waking it while nothing arrives.
    fn pump(
        &self,
        id: u64,
        replies: std::sync::mpsc::Receiver<(u64, Result<Reply, Error>)>,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let (sender, mut receiver) = channel::unbounded();
        let spawned = thread::Builder::new()
            .name("evb-view-pump".into())
            .spawn(move || {
                for (epoch, mut reply) in replies {
                    // GPUI images are BGRA; the engine sends straight RGBA.
                    match &mut reply {
                        Ok(Reply::Tile(tile)) => rgba_to_bgra(&mut tile.pixels),
                        Ok(Reply::DjvuTile(tile)) => rgba_to_bgra(&mut tile.pixels),
                        _ => {}
                    }
                    // Build the inventory off the UI thread. The session still
                    // admits the envelope before the result can be installed.
                    let text = match &mut reply {
                        Ok(Reply::Data { data, .. }) => data.take().and_then(PageData::decode),
                        _ => None,
                    };
                    if sender.unbounded_send((epoch, reply, text)).is_err() {
                        break;
                    }
                }
            });
        if spawned.is_err() {
            return Task::ready(());
        }
        cx.spawn(async move |this, cx| {
            while let Some((epoch, reply, text)) = receiver.next().await {
                if this
                    .update(cx, |viewer, cx| viewer.reply(id, epoch, reply, text, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
    }

    fn reply(
        &mut self,
        id: u64,
        epoch: u64,
        reply: Result<Reply, Error>,
        text: Option<PageData>,
        cx: &mut Context<Self>,
    ) {
        let Some(document) = self.document.as_mut().filter(|document| document.id == id) else {
            return;
        };
        let Some(reply) = document.session.accept(epoch, reply) else {
            return;
        };
        if let Some(digest) = document.session.rejected_appearance()
            && let Some(edits) = &mut document.edits
            && edits.discard_preview(digest)
        {
            document.refresh_slices();
            self.editor
                .feedback("The note preview failed. Your note is still available to save.");
        }
        let result = match reply {
            Ok(Reply::Tile(tile)) if matches!(document.source, Source::Pdf(_)) => document.upload(
                tile.generation,
                tile.width,
                tile.height,
                tile.pixels,
                &mut self.ledger,
            ),
            Ok(Reply::DjvuTile(tile)) => {
                let Source::Djvu(view) = &mut document.source else {
                    self.restart("unexpected DjVu reply");
                    return;
                };
                view.accept(document.tiles.pending(tile.generation), &tile)
                    .and_then(|()| {
                        document.upload(
                            tile.generation,
                            tile.rect[2],
                            tile.rect[3],
                            tile.pixels,
                            &mut self.ledger,
                        )
                    })
            }
            Ok(Reply::Released) => {
                if let Source::Djvu(view) = &mut document.source {
                    view.counters.retained_bytes = 0;
                    self.record(json!({"event":"djvu-released"}));
                }
                Ok(())
            }
            Ok(Reply::Data { generation, .. }) => {
                if let Some(page) = document.text.receive(generation, self.generation, text) {
                    let status = document.text.status(page);
                    let bytes = document.text.bytes();
                    self.record(json!({"event":"page-text","document":id,"page":page,"status":status,"bytes":bytes}));
                }
                Ok(())
            }
            Ok(Reply::Failed { generation, error }) => {
                let mut replan = false;
                if let Some(generation) = generation
                    && document.text.reading()
                {
                    document.text.receive(generation, self.generation, None);
                } else if let Some(generation) = generation {
                    if let Source::Djvu(view) = &mut document.source
                        && let Some(key) = document.tiles.pending(generation)
                    {
                        // Replan without a refused component instead of
                        // retrying its tiles on every frame.
                        view.refuse(key.page);
                        replan = true;
                    }
                    document
                        .tiles
                        .delivered(generation, false, &mut self.ledger);
                }
                self.record(json!({"event": "engine-error", "error": error.to_string()}));
                if replan {
                    cx.notify();
                    return;
                }
                Ok(())
            }
            Ok(Reply::Tile(_)) => Err(Error::new("protocol", "unexpected PDF tile")),
            Ok(_) => Ok(()),
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            self.fault(&error.to_string(), cx);
        }
        self.send_requests(cx);
        cx.notify();
    }

    fn fault(&mut self, why: &str, cx: &mut Context<Self>) {
        if self
            .document
            .as_ref()
            .is_some_and(|doc| matches!(doc.source, Source::Djvu(_)))
        {
            // A new process cannot establish that every component still
            // belongs to the same revision. Never mix epochs in one cache.
            self.close(cx);
            self.status = Status::Failed(why.into());
            self.record(json!({"event": "session-failed", "error": why}));
        } else {
            self.restart(why);
        }
    }

    /// The view process ended or broke the protocol: everything in flight
    /// is lost and a fresh process opens the same revision.
    fn restart(&mut self, why: &str) {
        let Some(document) = self.document.as_mut() else {
            return;
        };
        document.text.lost_in_flight();
        document.tiles.lost_in_flight(&mut self.ledger);
        // The fresh process answers on the same reply stream.
        let restarted = document.session.restart();
        let line = json!({"event": "restart", "why": why, "ok": restarted.is_ok()});
        self.record(line);
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.editor = editor::Editor::default();
        let Some(mut document) = self.document.take() else {
            if matches!(self.status, Status::Opening) {
                self.next_document += 1;
                self.status = Status::Empty;
                cx.notify();
            }
            return;
        };
        document.tiles.close(&mut self.ledger);
        let Document {
            session,
            tiles,
            name,
            id,
            ..
        } = document;
        self.closing.push(tiles);
        cx.background_executor()
            .spawn(async move { session.close() })
            .detach();
        self.record(json!({"event": "closed", "document": id, "name": name}));
        self.status = Status::Empty;
        self.geometry = None;
        self.planned.clear();
        cx.notify();
    }

    fn pages(&self) -> &[PageBox] {
        self.document
            .as_ref()
            .map_or(&[], |document| &document.pages)
    }

    /// The scale a layout of the given viewport uses now.
    fn scale(&self, viewport: (f64, f64)) -> f64 {
        let pages = self.pages();
        match self.zoom {
            Zoom::Manual(scale) => scale,
            Zoom::FitWidth => {
                let widths: Vec<f64> = pages
                    .iter()
                    .map(|page| page.turned_size(self.rotation).0)
                    .collect();
                fit_width_scale(&widths, self.page, viewport.0, self.continuous)
            }
            Zoom::FitHeight => {
                let height = pages
                    .get(self.page - 1)
                    .map_or(0.0, |page| page.turned_size(self.rotation).1);
                fit_height_scale(height, viewport.1)
            }
        }
    }

    /// The layout of the current state: every page in continuous mode, the
    /// current page alone in single mode.
    fn layout(&self, viewport: (f64, f64), scale_factor: f32) -> Geometry {
        let pages = self.pages();
        let turned = |page: &PageBox| page.turned_size(self.rotation);
        let shown: Vec<(f64, f64)> = if self.continuous {
            pages.iter().map(turned).collect()
        } else {
            pages.get(self.page - 1).map(turned).into_iter().collect()
        };
        Geometry::layout(&LayoutInput {
            pages: shown,
            scale: self.scale(viewport),
            gap: layout::GUTTER,
            scale_row_gap: self.continuous,
            padding: layout::GUTTER,
            round_step: Some(1.0 / f64::from(scale_factor)),
            viewport_width: viewport.0,
            viewport_height: viewport.1,
            padding_inline: layout::GUTTER,
            navigation_top_inset: 0.0,
        })
    }

    /// The page number of a geometry's page index.
    fn page_of(&self, index: usize) -> usize {
        if self.continuous {
            index + 1
        } else {
            self.page
        }
    }

    fn geometry_page(&self, page: usize) -> usize {
        if self.continuous { page } else { 1 }
    }

    /// Changes state with `change`, then restores `anchor` taken from the
    /// geometry before it, holding the page edges it filled.
    fn relayout_around(&mut self, focus: (f64, f64), change: impl FnOnce(&mut Self)) {
        let before = self.geometry.clone();
        let anchor_and_hold = before.as_ref().map(|geometry| {
            let anchor = geometry.anchor_from_scroll(
                self.scroll,
                (
                    focus.0 / geometry.viewport_width.max(1.0),
                    focus.1 / geometry.viewport_height.max(1.0),
                ),
            );
            let hold = geometry
                .page_rects
                .get(anchor.page.saturating_sub(1))
                .and_then(|rect| {
                    read_edge_hold(
                        rect.top - self.scroll.top,
                        rect.height,
                        geometry.viewport_height,
                        geometry.inset_top,
                    )
                });
            (anchor, hold)
        });
        let page_before = anchor_and_hold
            .and_then(|(anchor, _)| anchor.page.checked_sub(1))
            .map(|index| self.page_of(index));
        change(self);
        let geometry = self.layout(self.viewport, self.scale_factor);
        self.scroll = match (anchor_and_hold, page_before) {
            (Some((anchor, hold)), Some(page)) if self.continuous || page == self.page => geometry
                .scroll_for_anchor(
                    &Anchor {
                        page: self.geometry_page(page),
                        ..anchor
                    },
                    hold,
                ),
            _ => {
                geometry.scroll_for_anchor(&Anchor::page_start(self.geometry_page(self.page)), None)
            }
        };
        self.geometry = Some(geometry);
        self.rested = false;
    }

    fn zoom_to(&mut self, zoom: Zoom, focus: (f64, f64)) {
        self.relayout_around(focus, |viewer| viewer.zoom = zoom);
    }

    fn centre(&self) -> (f64, f64) {
        (self.viewport.0 / 2.0, self.viewport.1 / 2.0)
    }

    fn jump(&mut self, page: usize) {
        let count = self.pages().len();
        if count == 0 {
            return;
        }
        self.page = page.clamp(1, count);
        let geometry = self.layout(self.viewport, self.scale_factor);
        self.scroll =
            geometry.scroll_for_anchor(&Anchor::page_start(self.geometry_page(self.page)), None);
        self.geometry = Some(geometry);
        self.rested = false;
    }

    fn rotate(&mut self, quarter_turns: u16) {
        let centre = self.centre();
        self.relayout_around(centre, |viewer| {
            viewer.rotation = (viewer.rotation + quarter_turns * 90) % 360
        });
    }

    fn set_continuous(&mut self, continuous: bool) {
        if continuous == self.continuous {
            return;
        }
        let page = self.page;
        self.continuous = continuous;
        self.jump(page);
    }

    fn scroll_by(&mut self, dx: f64, dy: f64) {
        let Some(geometry) = &self.geometry else {
            return;
        };
        let max_top = (geometry.content_height - geometry.viewport_height).max(0.0);
        let top = self.scroll.top + dy;
        if !self.continuous {
            // Single mode turns the page at either end.
            let count = self.pages().len();
            if dy > 0.0 && self.scroll.top >= max_top && self.page < count {
                self.jump(self.page + 1);
                return;
            }
            if dy < 0.0 && self.scroll.top <= 0.0 && self.page > 1 {
                self.jump(self.page - 1);
                let geometry = self.layout(self.viewport, self.scale_factor);
                self.scroll.top = (geometry.content_height - geometry.viewport_height).max(0.0);
                return;
            }
        }
        self.scroll.top = top.clamp(0.0, max_top);
        let (min_left, max_left) = geometry.visible_horizontal_bounds(self.scroll.top, None);
        self.scroll.left = (self.scroll.left + dx).max(min_left).min(max_left);
        self.rested = false;
    }

    fn on_wheel(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(px(LINE));
        let (dx, dy) = (f64::from(f32::from(delta.x)), f64::from(f32::from(delta.y)));
        let zoom_modifier = event.modifiers.control || event.modifiers.platform;
        self.input("wheel", json!({"dx": dx, "dy": dy, "zoom": zoom_modifier}));
        if self.geometry.is_none() {
            return;
        }
        if zoom_modifier {
            let gain = if event.modifiers.platform {
                COMMAND_WHEEL_ZOOM_GAIN
            } else {
                1.0
            };
            let current = self.scale(self.viewport);
            let next =
                layout::clamp_manual_zoom(current * (dy * gain * WHEEL_ZOOM_SENSITIVITY).exp());
            let pointer = (
                f64::from(f32::from(event.position.x) - self.origin.0),
                f64::from(f32::from(event.position.y) - self.origin.1),
            );
            self.zoom_to(Zoom::Manual(next), pointer);
            self.zoom_settles = Some(Instant::now() + ZOOM_GRACE);
            let wait = cx.background_executor().timer(ZOOM_GRACE);
            cx.spawn(async move |this, cx| {
                wait.await;
                let _ = this.update(cx, |_, cx| cx.notify());
            })
            .detach();
        } else {
            // Wheel deltas follow the content: positive moves it down.
            let (dx, dy) = if event.modifiers.shift && dx == 0.0 {
                (-dy, 0.0)
            } else {
                (-dx, -dy)
            };
            self.scroll_by(dx, dy);
        }
        cx.notify();
    }

    fn end_selection(&mut self, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(document) = &mut self.document {
            if document.text.extend(event.position) {
                cx.notify();
            }
            document.text.end();
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.composing() {
            // A note owns its shortcuts and its contents never enter the diagnostics log.
            return;
        }
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;
        let secondary = if cfg!(target_os = "macos") {
            modifiers.platform
        } else {
            modifiers.control
        };
        let key = keystroke.key.as_str();
        self.input(
            "key",
            json!({"key": key, "secondary": secondary, "shift": modifiers.shift}),
        );
        let centre = self.centre();
        let step = history::document::shortcut(
            &history::document::Keystroke {
                key,
                control: modifiers.control,
                platform: modifiers.platform,
                alt: modifiers.alt,
                shift: modifiers.shift,
            },
            false,
        );
        match (secondary, key) {
            _ if step.is_some() => self.history(step == Some(history::ledger::Direction::Redo), cx),
            (true, "c") if !modifiers.alt && !modifiers.shift => {
                if let Some(document) = &self.document {
                    let text = document.text.copy_text();
                    if !text.is_empty() {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    }
                }
            }
            (true, "w") => {
                if self.may_close(false, window, cx) {
                    self.close(cx);
                }
            }
            (true, "s") if modifiers.shift => self.save_as(cx),
            (true, "s") => self.save(cx),
            (true, "h") if modifiers.shift => self.highlight(cx),
            (true, "n") if modifiers.shift => self.place_note(cx),
            (true, "=" | "+") => {
                let next = step_zoom(self.scale(self.viewport), 1);
                self.zoom_to(Zoom::Manual(next), centre);
            }
            (true, "-") => {
                let next = step_zoom(self.scale(self.viewport), -1);
                self.zoom_to(Zoom::Manual(next), centre);
            }
            (true, "0") => self.zoom_to(Zoom::Manual(1.0), centre),
            (true, "1") => self.zoom_to(Zoom::FitWidth, centre),
            (true, "2") => self.zoom_to(Zoom::FitHeight, centre),
            (false, digit) if digit.len() == 1 && digit.as_bytes()[0].is_ascii_digit() => {
                if self.entry.len() < 6 {
                    self.entry.push_str(digit);
                }
            }
            (false, "backspace") => {
                self.entry.pop();
            }
            (false, "escape") => {
                self.editor.reset_tools();
                self.entry.clear();
                if let Some(document) = &mut self.document {
                    document.text.clear();
                }
            }
            (false, "enter") => {
                if let Ok(page) = self.entry.parse::<usize>() {
                    self.jump(page);
                }
                self.entry.clear();
            }
            (false, "pagedown") | (false, "space") if !modifiers.shift => self.jump(self.page + 1),
            (false, "pageup") | (false, "space") => self.jump(self.page.saturating_sub(1).max(1)),
            (false, "home") => self.jump(1),
            (false, "end") => self.jump(self.pages().len()),
            (false, "down") => self.scroll_by(0.0, ARROW_STEP),
            (false, "up") => self.scroll_by(0.0, -ARROW_STEP),
            (false, "right") => self.scroll_by(ARROW_STEP, 0.0),
            (false, "left") => self.scroll_by(-ARROW_STEP, 0.0),
            _ => {}
        }
        cx.notify();
    }

    /// Lays out the page area, plans and requests tiles, and returns what
    /// to paint. Runs in the canvas prepaint with the area's real bounds.
    fn prepare(
        &mut self,
        bounds: Bounds<Pixels>,
        scale_factor: f32,
        read_notes: bool,
        cx: &mut Context<Self>,
    ) -> Frame {
        let viewport = (
            f64::from(f32::from(bounds.size.width)),
            f64::from(f32::from(bounds.size.height)),
        );
        self.origin = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
        if self.document.is_none() || viewport.0 <= 0.0 || viewport.1 <= 0.0 {
            return Frame::default();
        }
        if self.geometry.is_none() {
            self.viewport = viewport;
            self.scale_factor = scale_factor;
            self.jump(self.page);
        } else if viewport != self.viewport || scale_factor != self.scale_factor {
            let centre = self.centre();
            self.relayout_around(centre, |viewer| {
                viewer.viewport = viewport;
                viewer.scale_factor = scale_factor;
            });
        }
        let geometry = self.layout(viewport, scale_factor);
        let max_top = (geometry.content_height - geometry.viewport_height).max(0.0);
        self.scroll.top = self.scroll.top.clamp(0.0, max_top);
        let (min_left, max_left) = geometry.visible_horizontal_bounds(self.scroll.top, None);
        self.scroll.left = self.scroll.left.max(min_left).min(max_left);
        if self.continuous {
            self.page = geometry.page_indicator(self.scroll, self.page);
        }
        let placed = self.place(&geometry, scale_factor);
        self.geometry = Some(geometry);
        if let Some(document) = &mut self.document
            && matches!(document.source, Source::Pdf(_))
        {
            let sf = f64::from(scale_factor);
            document.text.read_notes = read_notes;
            document.text.place(placed.iter().map(|page| {
                let source = document.pages[page.page - 1];
                let (mut matrix, _, _) = page_transform(
                    source.view_box,
                    source.user_unit,
                    page.scale / sf,
                    page.rotation,
                );
                let x = page.origin.0 as f64 / sf + f64::from(self.origin.0);
                let y = page.origin.1 as f64 / sf + f64::from(self.origin.1);
                matrix[4] += x;
                matrix[5] += y;
                Placement {
                    number: page.page,
                    matrix,
                    bounds: Bounds::new(
                        point(px(x as f32), px(y as f32)),
                        size(
                            px(page.raster.0 as f32 / scale_factor),
                            px(page.raster.1 as f32 / scale_factor),
                        ),
                    ),
                }
            }));
        }
        let settling = self
            .zoom_settles
            .is_some_and(|until| Instant::now() < until);
        if !settling {
            self.zoom_settles = None;
            self.plan(&placed, viewport, scale_factor);
            self.send_requests(cx);
        }
        self.frame(&placed, bounds, scale_factor)
    }

    /// The pages that meet the viewport, in device pixels.
    fn place(&self, geometry: &Geometry, scale_factor: f32) -> Vec<Placed> {
        let sf = f64::from(scale_factor);
        let pages = self.pages();
        let visibility = geometry.visibility(self.scroll, 0.0);
        let Some((first, last)) = visibility.range else {
            return Vec::new();
        };
        let mut placed = Vec::new();
        for (index, rect) in geometry
            .page_rects
            .iter()
            .enumerate()
            .take(last)
            .skip(first - 1)
        {
            let page = self.page_of(index);
            let Some(page_box) = pages.get(page - 1) else {
                continue;
            };
            let grid = pixel_grid(rect.width, rect.height, sf);
            placed.push(Placed {
                page,
                origin: (
                    ((rect.left - self.scroll.left) * sf).round() as i64,
                    ((rect.top - self.scroll.top) * sf).round() as i64,
                ),
                raster: (grid.pixel_width, grid.pixel_height),
                scale: self.scale(self.viewport) * sf,
                rotation: (page_box.rotation + self.rotation) % 360,
            });
        }
        // The most visible page first: it gets its tiles first.
        if let Some(most) = visibility.most_visible {
            let most = self.page_of(most - 1);
            placed.sort_by_key(|page| page.page != most);
        }
        placed
    }

    fn key(&self, page: &Placed, rect: [u32; 4]) -> Option<TileKey> {
        let document = self.document.as_ref()?;
        if document.source.unavailable(page.page) {
            return None;
        }
        Some(TileKey {
            document: document.id,
            revision: document.revision.clone(),
            appearance: document.appearance_on(page.page as u32),
            page: page.page as u32,
            rotation: page.rotation,
            scale: page.scale.to_bits(),
            raster: page.raster,
            rect,
        })
    }

    fn plan(&mut self, placed: &[Placed], viewport: (f64, f64), scale_factor: f32) {
        let sf = f64::from(scale_factor);
        let device = (
            (viewport.0 * sf).ceil() as i64,
            (viewport.1 * sf).ceil() as i64,
        );
        let mut wanted = Vec::new();
        for page in placed {
            let visible = [
                -page.origin.0,
                -page.origin.1,
                device.0 - page.origin.0,
                device.1 - page.origin.1,
            ];
            for rect in tiles::grid(page.raster.0, page.raster.1, visible, self.options.tile) {
                wanted.extend(self.key(page, rect));
            }
        }
        if wanted != self.planned {
            self.generation += 1;
            self.planned = wanted.clone();
            if let Some(document) = self.document.as_mut() {
                document.tiles.plan(wanted, &mut self.ledger);
            }
        } else if let Some(document) = self.document.as_mut()
            && document.tiles.missing() > 0
        {
            // Retired tiles gave their bytes back: try the refused ones.
            document.tiles.plan(wanted, &mut self.ledger);
        }
    }

    fn send_requests(&mut self, cx: &mut Context<Self>) {
        let generation = self.generation;
        let Some(document) = self.document.as_mut() else {
            return;
        };
        // Do not advance the session generation past a read still owed.
        // Its page is held by the document, and its reply retires the slot.
        if document.text.reading() {
            return;
        }
        if self
            .planned
            .iter()
            .any(|key| key.appearance != document.appearance_on(key.page))
        {
            // A reply for the old plan raced an edit. Prepare the next frame first.
            return;
        }
        if let Some(edits) = &document.edits {
            match document.session.prepare_appearance(edits.appearance()) {
                Ok(true) => {}
                Ok(false) => return,
                Err(error) => {
                    self.fault(&error.to_string(), cx);
                    return;
                }
            }
        }
        let mut failed = None;
        while let Some(key) = document.tiles.next_request(generation, &self.ledger) {
            let Source::Pdf(slice) = &document.source else {
                if let Err(error) = document
                    .session
                    .render_djvu(viewport_djvu::request(&key, generation))
                {
                    failed = Some(error.to_string());
                    break;
                }
                continue;
            };
            let Some(page) = document.pages.get(key.page as usize - 1) else {
                continue;
            };
            let (mut matrix, _, _) = page_transform(
                page.view_box,
                page.user_unit,
                f64::from_bits(key.scale),
                key.rotation,
            );
            matrix[4] -= f64::from(key.rect[0]);
            matrix[5] -= f64::from(key.rect[1]);
            let request = TileRequest {
                generation,
                page: key.page,
                matrix,
                width: key.rect[2],
                height: key.rect[3],
                slice: document
                    .changed_pages
                    .get(&key.page)
                    .map_or(slice, |(edited, _)| edited)
                    .clone(),
            };
            if let Err(error) = document.session.render(request) {
                failed = Some(error.to_string());
                break;
            }
        }
        if failed.is_none()
            && document.tiles.in_flight_len() == 0
            && document.tiles.missing() == 0
            && self.zoom_settles.is_none()
            && let Some(query) = document.text.request(generation, self.page)
            && let Err(error) = document.session.read_viewer_data(generation, query)
        {
            failed = Some(error.to_string());
        }
        if let Some(error) = failed {
            self.fault(&error, cx);
        }
    }

    fn frame(&mut self, placed: &[Placed], bounds: Bounds<Pixels>, scale_factor: f32) -> Frame {
        let sf = scale_factor;
        let to_logical = |x: f64, y: f64, w: f64, h: f64| {
            Bounds::new(
                point(
                    bounds.origin.x + px(x as f32 / sf),
                    bounds.origin.y + px(y as f32 / sf),
                ),
                size(px(w as f32 / sf), px(h as f32 / sf)),
            )
        };
        let mut frame = Frame {
            zoom: self.scale(self.viewport) as f32,
            ..Frame::default()
        };
        let Some(document) = &self.document else {
            return frame;
        };
        for page in placed {
            let (x, y) = (page.origin.0 as f64, page.origin.1 as f64);
            frame.pages.push(to_logical(
                x,
                y,
                f64::from(page.raster.0),
                f64::from(page.raster.1),
            ));
            let Some(probe) = self.key(page, [0, 0, 0, 0]) else {
                continue;
            };
            // Tiles of this page at another scale stand in, scaled, under
            // the wanted ones until those arrive.
            let mut stand_ins: Vec<(Bounds<Pixels>, Arc<RenderImage>, Option<TileKey>)> =
                Vec::new();
            for (key, image) in document.tiles.stand_ins(&probe) {
                let ratio = page.scale / f64::from_bits(key.scale);
                let [tx, ty, tw, th] = key.rect.map(f64::from);
                stand_ins.push((
                    to_logical(x + tx * ratio, y + ty * ratio, tw * ratio, th * ratio),
                    image.clone(),
                    Some(key.clone()),
                ));
            }
            frame.images.extend(stand_ins);
            for key in self.planned.iter().filter(|key| key.same_raster(&probe)) {
                if let Some(image) = document.tiles.image(key) {
                    let [tx, ty, tw, th] = key.rect.map(f64::from);
                    frame.images.push((
                        to_logical(x + tx, y + ty, tw, th),
                        image.clone(),
                        Some(key.clone()),
                    ));
                }
            }
        }
        frame
    }

    /// After the canvas painted: mark painted tiles, drain retired ones,
    /// log a rest, and return the images the window may drop.
    fn painted(&mut self, keys: Vec<TileKey>, cx: &mut Context<Self>) -> Vec<Arc<RenderImage>> {
        let mut dropped = Vec::new();
        if let Some(document) = self.document.as_mut() {
            for key in &keys {
                document.tiles.painted(key, &mut self.ledger);
            }
            dropped.extend(document.tiles.frame_painted(&mut self.ledger));
        }
        for tiles in &mut self.closing {
            dropped.extend(tiles.frame_painted(&mut self.ledger));
        }
        let had_closing = !self.closing.is_empty();
        self.closing.retain(|tiles| tiles.draining() > 0);
        if had_closing && self.closing.is_empty() {
            let line = json!({"event": "drained", "ledger": self.ledger_json()});
            self.record(line);
            self.advance_script(cx);
        }
        self.released = !dropped.is_empty();
        self.check_rest(cx);
        dropped
    }

    fn ledger_json(&self) -> Value {
        json!({"cpu": self.ledger.cpu(), "gpu": self.ledger.gpu(), "leases": self.ledger.leases(),
            "peak": [self.ledger.peak().0, self.ledger.peak().1], "empty": self.ledger.is_empty()})
    }

    fn check_rest(&mut self, cx: &mut Context<Self>) {
        if self.rested || self.zoom_settles.is_some() {
            return;
        }
        let Some(document) = &self.document else {
            return;
        };
        if !document.tiles.at_rest() {
            return;
        }
        if document.source.unavailable(self.page) {
            self.rested = true;
            self.record(json!({"event": "unavailable", "page": self.page}));
            self.advance_script(cx);
            return;
        }
        if self.planned.is_empty() {
            return;
        }
        self.rested = true;
        let sf = f64::from(self.scale_factor);
        let geometry = self.geometry.clone().expect("laid out");
        let placed = self.place(&geometry, self.scale_factor);
        let pages: Vec<Value> = placed
            .iter()
            .filter_map(|page| {
                let page_box = document.pages.get(page.page - 1)?;
                let mut info = json!({
                    "page": page.page,
                    "device": [
                        page.origin.0 + (f64::from(self.origin.0) * sf).round() as i64,
                        page.origin.1 + (f64::from(self.origin.1) * sf).round() as i64,
                        page.raster.0, page.raster.1,
                    ]
                });
                match &document.source {
                    Source::Pdf(_) => {
                        let (matrix, _, _) = page_transform(
                            page_box.view_box,
                            page_box.user_unit,
                            page.scale,
                            page.rotation,
                        );
                        info["matrix"] = json!(matrix);
                    }
                    Source::Djvu(view) if view.unavailable(page.page as u32) => {
                        info["unavailable"] = json!(true)
                    }
                    Source::Djvu(_) => {
                        info["sourcePixels"] = json!(&page_box.view_box[2..]);
                        info["dpi"] = json!((72. / page_box.user_unit).round());
                    }
                }
                Some(info)
            })
            .collect();
        let mut line = json!({
            "event": "rest",
            "document": document.id,
            "page": self.page,
            "zoom": self.scale(self.viewport),
            "fit": format!("{:?}", self.zoom),
            "rotation": self.rotation,
            "continuous": self.continuous,
            "scaleFactor": self.scale_factor,
            "viewport": [self.viewport.0, self.viewport.1],
            "scroll": [self.scroll.left, self.scroll.top],
            "pages": pages,
            "tiles": document.tiles.len(),
            "missing": document.tiles.missing(),
            "counts": {"requests": document.tiles.counts.requests, "delivered": document.tiles.counts.delivered,
                "stale": document.tiles.counts.stale, "refused": document.tiles.counts.refused,
                "evicted": document.tiles.counts.evicted},
            "ledger": self.ledger_json(),
            "buttons": TOOLBAR_CHILDREN
                .iter()
                .zip(&self.buttons)
                .filter(|(name, _)| !name.is_empty())
                .map(|(name, bounds)| {
                    let rect = [bounds.origin.x, bounds.origin.y, bounds.size.width, bounds.size.height]
                        .map(|value| f64::from(f32::from(value)));
                    (name.to_string(), json!(rect))
                })
                .collect::<serde_json::Map<String, Value>>(),
            "sinceInputMs": (self.last_input.elapsed().as_secs_f64() * 1e5).round() / 100.0,
        });
        if let Some(Document {
            source: Source::Djvu(view),
            session,
            ..
        }) = &mut self.document
        {
            let counts = view.counters;
            line["djvu"] = json!({"epoch": counts.epoch, "componentReads": counts.component_reads,
                "decodes": counts.decodes, "retainedBytes": counts.retained_bytes});
            // The worker's conversion cache is separate from UI tile leases.
            // Let tiles of a page share their decode, then shed excess RGB
            // at rest against the section 5.5 decoder allowance.
            if counts.retained_bytes > 40 << 20
                && let Err(error) = session.release()
            {
                self.fault(&error.to_string(), cx);
                return;
            }
        }
        self.record(line);
        self.advance_script(cx);
    }

    /// Takes the next script step once the last one rested or drained.
    fn advance_script(&mut self, cx: &mut Context<Self>) {
        let busy = !self.closing.is_empty()
            || matches!(self.status, Status::Opening)
            || (self.document.is_some() && !self.rested);
        if self.stepping || busy || self.options.script.is_empty() {
            return;
        }
        self.stepping = true;
        let pause = self.options.pause;
        let wait = cx.background_executor().timer(pause);
        cx.spawn(async move |this, cx| {
            wait.await;
            let _ = this.update(cx, |viewer, cx| viewer.take_step(cx));
        })
        .detach();
    }

    fn take_step(&mut self, cx: &mut Context<Self>) {
        self.stepping = false;
        let Some(step) = self.script.pop_front() else {
            self.record(json!({"event": "script-done", "ledger": self.ledger_json()}));
            // A last quiet moment for an external sample, then exit.
            let wait = cx.background_executor().timer(Duration::from_millis(1500));
            self.stepping = true;
            cx.spawn(async move |_, cx| {
                wait.await;
                cx.update(|cx| cx.quit());
            })
            .detach();
            return;
        };
        self.input("script", json!({"step": format!("{step:?}")}));
        let centre = self.centre();
        match step {
            Step::Jump(page) => {
                let count = self.pages().len().max(1);
                self.jump((page - 1) % count + 1);
            }
            Step::Zoom(scale) => {
                self.zoom_to(Zoom::Manual(layout::clamp_manual_zoom(scale)), centre)
            }
            Step::FitWidth => self.zoom_to(Zoom::FitWidth, centre),
            Step::FitPage => self.zoom_to(Zoom::FitHeight, centre),
            Step::Rotate => self.rotate(1),
            Step::Continuous(continuous) => self.set_continuous(continuous),
            Step::Close => self.close(cx),
            Step::Open => match self.options.file.clone() {
                Some(file) => self.open(file, cx),
                None => self.advance_script(cx),
            },
            Step::Cycle(cycle) => {
                // Quiescence, then the mark, then quiet long enough for an
                // external whole-tree sample to finish before the next step.
                self.stepping = true;
                let executor = cx.background_executor().clone();
                cx.spawn(async move |this, cx| {
                    executor.timer(Duration::from_millis(1500)).await;
                    let _ = this.update(cx, |viewer, _| {
                        let line = json!({"event": "cycle", "cycle": cycle, "ledger": viewer.ledger_json()});
                        viewer.record(line);
                    });
                    executor.timer(Duration::from_millis(4000)).await;
                    let _ = this.update(cx, |viewer, cx| {
                        viewer.stepping = false;
                        viewer.advance_script(cx);
                    });
                })
                .detach();
            }
        }
        cx.notify();
    }

    fn zoom_label(&self) -> String {
        if self.document.is_none() {
            return "–".into();
        }
        format!("{:.0}%", self.scale(self.viewport) * 100.0)
    }

    fn button(
        id: &'static str,
        label: &str,
        description: &str,
        cx: &mut Context<Self>,
        action: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> impl IntoElement {
        let name = SharedString::from(description.to_string());
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(name)
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(rgb(0xb8b8b8))
            .bg(rgb(0xf6f6f6))
            .cursor_pointer()
            .child(SharedString::from(label.to_string()))
            .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                window.prevent_default()
            })
            .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                viewer.input("click", json!({"button": id}));
                action(viewer, cx);
                window.focus(&viewer.focus, cx);
                cx.notify();
            }))
    }
}

/// Swaps red and blue in place: straight RGBA in, BGRA out.
pub fn rgba_to_bgra(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
}

impl Viewer {
    fn header(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        if let Some(header) = self.edit_header(cx) {
            return header;
        }
        let entity = cx.entity();
        let status: SharedString = match &self.status {
            Status::Empty => "No document. Run: evb-viewer-next FILE".into(),
            Status::Opening => "Opening…".into(),
            Status::Open => {
                let count = self.pages().len();
                match self.entry.is_empty() {
                    true if self
                        .document
                        .as_ref()
                        .is_some_and(|doc| doc.source.unavailable(self.page)) =>
                    {
                        format!("Page {} of {count} unavailable", self.page).into()
                    }
                    true => {
                        let status = self
                            .document
                            .as_ref()
                            .map_or("", |d| d.text.status(self.page));
                        format!("Page {} of {count}  {status}", self.page).into()
                    }
                    false => format!("Go to page {}▏ of {count}", self.entry).into(),
                }
            }
            Status::Failed(error) => {
                // No document is open. Give the error the width of the window
                // instead of squeezing it behind the inactive page controls.
                let message = SharedString::from(format!("Cannot open: {error}"));
                return div()
                    .id("open-error")
                    .role(Role::Alert)
                    .aria_label(message.clone())
                    .w_full()
                    .overflow_y_scroll()
                    .whitespace_normal()
                    .p_3()
                    .child(message)
                    .into_any_element();
            }
        };
        let title: SharedString = self
            .document
            .as_ref()
            .map_or("".into(), |document| document.name.clone().into());
        let mode = if self.continuous {
            "Continuous"
        } else {
            "Single page"
        };
        div()
            .h(px(TOOLBAR))
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .px_2()
            .bg(rgb(0xe9e9e9))
            .border_b_1()
            .border_color(rgb(0xc8c8c8))
            .text_sm()
            .on_children_prepainted({
                let entity = entity.clone();
                move |bounds, _, cx| entity.update(cx, |viewer, _| viewer.buttons = bounds)
            })
            .child(Self::button(
                "zoom-out",
                "−",
                "Zoom out",
                cx,
                |viewer, _| {
                    let next = step_zoom(viewer.scale(viewer.viewport), -1);
                    viewer.zoom_to(Zoom::Manual(next), viewer.centre());
                },
            ))
            .child(
                div()
                    .id("zoom")
                    .min_w(px(52.0))
                    .child(SharedString::from(self.zoom_label())),
            )
            .child(Self::button("zoom-in", "+", "Zoom in", cx, |viewer, _| {
                let next = step_zoom(viewer.scale(viewer.viewport), 1);
                viewer.zoom_to(Zoom::Manual(next), viewer.centre());
            }))
            .child(Self::button(
                "fit-width",
                "Fit width",
                "Fit width",
                cx,
                |viewer, _| viewer.zoom_to(Zoom::FitWidth, viewer.centre()),
            ))
            .child(Self::button(
                "fit-page",
                "Fit page",
                "Fit page",
                cx,
                |viewer, _| viewer.zoom_to(Zoom::FitHeight, viewer.centre()),
            ))
            .child(Self::button(
                "rotate-ccw",
                "⟲",
                "Rotate view counterclockwise",
                cx,
                |viewer, _| viewer.rotate(3),
            ))
            .child(Self::button(
                "rotate-cw",
                "⟳",
                "Rotate view clockwise",
                cx,
                |viewer, _| viewer.rotate(1),
            ))
            .child(Self::button(
                "mode",
                mode,
                "Toggle continuous scroll",
                cx,
                |viewer, _| viewer.set_continuous(!viewer.continuous),
            ))
            .child(div().id("page").px_2().child(status))
            .child(div().flex_1())
            .child(
                div()
                    .id("title")
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(0x5a5a5a))
                    .child(title),
            )
            .when(self.editable(), |bar| {
                bar.child(Self::button("edit", "Edit", "Edit PDF", cx, |viewer, _| {
                    viewer.editor.show()
                }))
            })
            .into_any_element()
    }
}

impl Render for Viewer {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let toolbar = self.header(cx);
        // GPUI invokes the document's accessibility callback after the
        // canvas has prepainted, so it sees exactly this frame's placements.
        let accessible = Rc::new(Cell::new(
            None::<(u64, f32, Layer, crate::pilot_edit::NoteEdits)>,
        ));
        let area = div()
            .id("pages")
            .role(Role::Document)
            .aria_label("Pages")
            .a11y_synthetic_children({
                let accessible = accessible.clone();
                move |builder| {
                    if let Some((id, scale, text, note)) = accessible.take() {
                        text.accessible(id, scale, note, builder);
                    }
                }
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|viewer, event: &MouseDownEvent, window, cx| {
                    if viewer.note_pointer(event.position, window, cx) {
                        // The reader's focusable ancestor receives this mouse-down
                        // next. Let the newly opened field keep keyboard focus.
                        window.prevent_default();
                        return;
                    }
                    window.focus(&viewer.focus, cx);
                    if let Some(document) = &mut viewer.document {
                        document.text.begin(event.position);
                        cx.notify();
                    }
                }),
            )
            .on_mouse_move(cx.listener(|viewer, event: &MouseMoveEvent, _, cx| {
                if event.dragging()
                    && let Some(document) = &mut viewer.document
                    && document.text.extend(event.position)
                {
                    cx.notify();
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::end_selection))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::end_selection))
            .flex_1()
            .w_full()
            .overflow_hidden()
            .bg(rgb(0x8a8d91))
            .on_scroll(cx.listener(|viewer, event: &ScrollEvent, _, cx| viewer.on_wheel(event, cx)))
            .child(
                canvas(
                    {
                        let entity = entity.clone();
                        move |bounds, window, cx| {
                            let scale_factor = window.scale_factor();
                            entity.update(cx, |viewer, cx| {
                                let frame = viewer.prepare(
                                    bounds,
                                    scale_factor,
                                    window.is_a11y_active(),
                                    cx,
                                );
                                if window.is_a11y_active()
                                    && let Some(document) = &viewer.document
                                {
                                    accessible.set(Some((
                                        document.id,
                                        scale_factor,
                                        document.text.clone(),
                                        document
                                            .edits
                                            .as_ref()
                                            .map(PilotEdit::note_edits)
                                            .unwrap_or_default(),
                                    )));
                                }
                                frame
                            })
                        }
                    },
                    move |_, frame: Frame, window, cx| {
                        // The paper shadow of the Electron reader, offset and
                        // blur scaled with the page (#2516).
                        let shadow = [BoxShadow {
                            color: hsla(0.0, 0.0, 0.0, 0.18),
                            offset: point(px(0.0), px(frame.zoom)),
                            blur_radius: px(4.0 * frame.zoom),
                            spread_radius: px(0.0),
                            inset: false,
                        }];
                        for page in &frame.pages {
                            window.paint_drop_shadows(*page, Corners::default(), &shadow);
                            window.paint_quad(fill(*page, rgb(0xffffff)));
                        }
                        let mut keys = Vec::with_capacity(frame.images.len());
                        for (bounds, image, key) in frame.images {
                            let _ = window.paint_image(
                                bounds,
                                bounds,
                                Corners::default(),
                                image,
                                0,
                                false,
                            );
                            keys.extend(key);
                        }
                        if let Some(document) = &entity.read(cx).document {
                            let overlay = document
                                .edits
                                .as_ref()
                                .and_then(PilotEdit::highlight_overlay);
                            document.text.paint(
                                window,
                                overlay
                                    .as_ref()
                                    .map(|(number, quads)| (*number, quads.as_slice())),
                            );
                        }
                        let dropped = entity.update(cx, |viewer, cx| viewer.painted(keys, cx));
                        for image in dropped {
                            let _ = window.drop_image(image);
                        }
                        let busy = entity.read(cx).busy();
                        if busy {
                            window.request_animation_frame();
                        }
                    },
                )
                .size_full(),
            );
        div()
            .id("viewer")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .on_action(cx.listener(|viewer, _: &field::CommitNote, window, cx| {
                viewer.commit_note(window, cx)
            }))
            .on_action(cx.listener(|viewer, _: &field::CancelNote, window, cx| {
                viewer.cancel_note(window, cx)
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0xffffff))
            .text_color(rgb(0x1f1f1f))
            .child(toolbar)
            .child(area)
    }
}

impl Viewer {
    /// Another frame is needed to drain retired tiles or to log a rest.
    fn busy(&self) -> bool {
        !self.closing.is_empty()
            || self.document.as_ref().is_some_and(|document| {
                document.tiles.draining() > 0 || (self.released && document.tiles.missing() > 0)
            })
            || (!self.rested
                && self
                    .document
                    .as_ref()
                    .is_some_and(|document| document.tiles.at_rest()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_rgba_becomes_gpui_bgra_and_a_swapped_control_differs() {
        let mut pixels = vec![0xd0, 0x10, 0x20, 0xff, 0x00, 0x00, 0xff, 0x80];
        rgba_to_bgra(&mut pixels);
        assert_eq!(pixels, [0x20, 0x10, 0xd0, 0xff, 0xff, 0x00, 0x00, 0x80]);
        let mut control = pixels.clone();
        rgba_to_bgra(&mut control);
        assert_ne!(
            control, pixels,
            "a second swap is the deliberately swapped control"
        );
    }
}
