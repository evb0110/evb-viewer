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
pub(crate) mod agent;
mod annotations;
mod annotations_panel;
mod bookmarks;
mod capture;
pub(crate) mod chrome;
mod comments;
mod context_menu;
mod controls;
mod editor;
mod export;
mod figures;
#[cfg(test)]
pub(crate) use figures::read_saved as read_saved_picture;
mod find;
mod health;
mod input;
mod interactions;
mod link_tip;
mod margins;
mod marked_words;
mod page_entry;
mod page_raster;
mod pages;
mod place;
mod quiet;
mod reader;
mod results;
mod review;
mod scan;
mod scrollbar;
mod search_all;
mod stretched;
mod styles;
pub(crate) use chrome::SharedChrome;
pub(crate) use controls::{AboutFrom, AgentSaveAnswer, ChoiceRow, RestartState};
pub(crate) use export::losses_in_files;
pub(crate) use reader::Readers;
mod tab;
pub(crate) use tab::SIDEBAR_MIN_DOCUMENT_WIDTH;
pub use tab::{
    LostWork, Silent, TabEvent, TabLifecycleInput, TabSeed, TabTemperature, ViewState,
    WorkspaceContext, resolve_tab_lifecycle,
};
pub(crate) use tab::{Panels, RestoreGroup, Sides, opening_state};
pub(crate) mod pilot;
mod thumbnails;
mod unit;
pub(crate) mod wheel;
use crate::shell::status::{Message as _, Voice};
use crate::{
    application::{self, grant::Grant},
    djvu,
    engine::{self, Error, Reply},
    field,
    jobs::files,
    layout::{
        self, Anchor, Geometry, PageBox, Scroll, page_transform, pixel_grid, read_edge_hold,
        step_zoom,
    },
    ledger::{Ledger, Pool, Tier},
    page_labels::PageLabels,
    pilot_edit::{OpenedFile, PilotEdit},
    selection::layer::{Layer, PageData, Placement, Press, paint_mark},
    session::{Session, TileRequest},
    shell::{catalog::Strings, commands::Action, settings::Settings, theme::Theme},
    tiles::{self, Delivery, PageReveal, TileKey, Tiles},
    viewport_djvu::Djvu,
    worker,
};
use futures::{StreamExt, channel::mpsc as channel};
use gpui::{
    Bounds, BoxShadow, ContentMask, Context, Corners, FocusHandle, Hitbox, HitboxBehavior,
    IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ParentElement, PinchEvent, Pixels, Point, Render, RenderImage, Role, ScrollEvent, Styled, Task,
    Window, canvas, div, fill, hsla, point, prelude::*, px, rgb, size,
};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    fs,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

/// Toolbar height in logical pixels: whole device pixels at 1, 1.25, 1.5
/// and 2, so the page area starts on the device grid.
const TOOLBAR: f32 = crate::ui::tokens::TOOLBAR_ROW_HEIGHT;
/// How long a page rests before the pages and zoom steps left behind go.
const REST_RELEASE: Duration = Duration::from_secs(2);
/// How long a tab is hidden before only its page stays. Quick switching back reads nothing again.
const HIDDEN_RELEASE: Duration = Duration::from_secs(1);
/// After this pause, replace any unfinished sample with the final view.
const ZOOM_GRACE: Duration = Duration::from_millis(28);

fn wheel_zoom_grace(delta: gpui::ScrollDelta) -> Duration {
    match delta {
        gpui::ScrollDelta::Lines(_) => Duration::ZERO,
        gpui::ScrollDelta::Pixels(_) => ZOOM_GRACE,
    }
}

const LINE: f32 = 20.0;
/// A zoom-to-area drag smaller than this in either direction is a click.
const AREA_MIN: f64 = 4.0;
const ARROW_STEP: f64 = 40.0;

#[derive(Clone, Debug)]
pub struct Options {
    pub pilot: bool,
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
    /// Physical memory in bytes to choose the section 5.5 tier by, instead
    /// of the host's (lanes only).
    pub memory: Option<u64>,
}

/// The process's one reservation pool: every window joins it.
struct MemoryPool(Pool);

impl gpui::Global for MemoryPool {}

/// The host memory tier of the process-wide pool, used for inactive tab memory
/// lifecycle decisions (W22).
/// Static host tier of the process-wide raster pool (used for whole-tab
/// lifecycle policy so short live RAM dips never close inactive documents).
pub(crate) fn pool_tier(cx: &gpui::App) -> Tier {
    cx.try_global::<MemoryPool>()
        .and_then(|pool| pool.0.static_tier().or_else(|| pool.0.tier()))
        .unwrap_or_else(|| Tier::for_memory(crate::ledger::host_memory()))
}

pub(crate) fn memory_pool(cx: &gpui::App) -> Option<Pool> {
    cx.try_global::<MemoryPool>().map(|pool| pool.0.clone())
}

pub(crate) fn speculative_admission_allowed(cx: &gpui::App) -> bool {
    cx.try_global::<MemoryPool>()
        .is_none_or(|pool| pool.0.speculative_allowed())
}

#[cfg(test)]
pub(crate) fn install_memory_pool_for_test(pool: Pool, cx: &mut gpui::App) {
    cx.set_global(MemoryPool(pool));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReleaseScope {
    DropAll,
    KeepVisiblePage,
    /// The tab went behind another one and comes back as it was: page and page list stay.
    KeepShown,
    /// The page on screen rests: what is planned and the pages beside it stay.
    KeepNear,
}

/// Snapshot of the process-wide raster reservation pool for Task Manager.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PoolSnapshot {
    pub policy: crate::ledger::Policy,
    pub gpu_bytes: u64,
    pub gpu_peak_bytes: u64,
    pub tier: Option<Tier>,
}

/// The first viewer installed the pool.
pub(crate) fn pool_snapshot(cx: &gpui::App) -> PoolSnapshot {
    let pool = &cx.global::<MemoryPool>().0;
    PoolSnapshot {
        policy: pool.policy(),
        gpu_bytes: pool.totals().1,
        gpu_peak_bytes: pool.peak().1,
        tier: pool.tier(),
    }
}

/// Summary of one open document view for Task Manager sampling.
#[derive(Clone, Debug)]
pub(crate) struct TaskManagerDocInfo {
    pub document_key: u64,
    pub name: String,
    pub is_djvu: bool,
    pub page_count: usize,
    pub current_page: usize,
    pub path: PathBuf,
    pub reader_pid: Option<u32>,
    pub reader_active_requests: usize,
    pub mutating: bool,
    pub tile_breakdown: crate::tiles::TileMemoryBreakdown,
    pub preview_memory_bytes: u64,
    pub preview_disk_bytes: u64,
}

/// A pointer drag on the pages that is not a text selection.
#[derive(Clone, Copy, Debug)]
enum Drag {
    /// Pointer offset from the start of the scrollbar thumb.
    Thumb(gpui::Axis, crate::ui::scrollbar::Grip),
    /// The hand tool or middle mouse button moves the pages with the pointer (A04). Last, where the
    /// press was.
    Pan(gpui::Point<Pixels>, MouseButton, gpui::Point<Pixels>),
    /// The area being dragged out for `Viewer::area`, or to zoom (#2510), from where it started.
    Area(gpui::Point<Pixels>, gpui::Point<Pixels>),
    /// Annotation press consumed while a previous page was still visible.
    HeldPage(MouseButton),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Zoom {
    FitWidth,
    FitHeight,
    Manual(f64),
}

enum Status {
    Empty,
    Opening,
    Presenting,
    Open,
    Failed(String),
}

struct Document {
    grant: Grant,
    lease: Option<Arc<crate::store::lease::ReadLease>>,
    id: u64,
    name: String,
    /// The file the search worker reads (M16).
    path: PathBuf,
    /// The document's search, started by its first query.
    search: Option<(crate::search::Search, Task<()>)>,
    revision: Arc<str>,
    pages: Vec<PageBox>,
    /// Bumped whenever `pages` changes in-place (for example when streamed exact
    /// page sizes replace provisional page-1 sizes under V-R11).
    pages_generation: u64,
    reader: Arc<reader::Reader>,
    session: reader::Client,
    text: Layer,
    tiles: Tiles<Arc<RenderImage>>,
    /// Cached rotated BGRA stand-in images keyed by `(original_tile, delta_deg)` (V-R08).
    rotated_stand_ins: std::collections::HashMap<(TileKey, u16), Arc<RenderImage>>,
    /// Retired rotated stand-ins awaiting `window.drop_image` in `painted()`.
    dropped_stand_ins: Vec<Arc<RenderImage>>,
    source: Source,
    appearance: u64,
    edits: Option<PilotEdit>,
    changed_pages: std::collections::BTreeMap<u32, (Value, u64)>,
    /// How often a page was asked for again when the engine had listed the installed fonts: more
    /// than once only if the engine started again.
    font_redraws: std::collections::HashMap<u32, u64>,
    /// The FreeText previews `changed_pages` names.
    previews: Vec<Arc<crate::pilot_edit::Appearance>>,
    /// The annotations a gesture holds, which this view paints alone.
    hidden: Vec<String>,
    /// The placed pictures this view paints: a saved one leaves its page once its pixels are here.
    pictures: RefCell<figures::Rasters>,
    settling: annotations::Settling,
    _pump: Task<()>,
    /// Bounded on-disk profile preview cache keyed by file content hash (D44).
    preview_cache: Option<Arc<crate::preview_cache::DocCache>>,
    /// 1-based pages known to be present in `preview_cache`.
    preview_cached_pages: std::collections::HashSet<u32>,
    /// Bounded in-memory compressed JPEG bytes (`<= 16 MiB`) preloaded from
    /// `preview_cache` so Frame 1 of fast scrubbing decodes in ~0.1 ms with zero disk I/O.
    preview_cached_jpegs: std::collections::HashMap<u32, Arc<[u8]>>,
    preview_cached_jpeg_bytes: usize,
    /// 1-based pages currently being read/decoded from `preview_cache`.
    preview_loading_pages: std::collections::HashSet<u32>,
    /// 1-based pages whose last disk preview insert was refused by the ledger,
    /// recording the exact raster byte size needed before retrying.
    preview_refused_bytes: std::collections::HashMap<u32, u64>,
    /// 1-based pages whose background `preview_cache` write is in flight.
    preview_writing_pages: std::collections::HashSet<u32>,
    /// 1-based pages whose `preview_cache` write failed or was refused in this open pass.
    preview_warm_failed_pages: std::collections::HashSet<u32>,
    /// Active idle background preview render, outside the visible tile ledger.
    idle_preview_in_flight: Option<(u64, TileKey)>,
    /// Background initialization (SHA-256 hash + directory scan + pruning).
    _preview_init_task: Option<Task<()>>,
    /// Low-priority idle preview warmer; cancelled immediately on user input.
    _preview_warm_task: Option<Task<()>>,
    /// A shared reader was busy with ordinary work when this base was offered.
    base_retry_task: Option<Task<()>>,
    /// Printed labels from the reader's catalog (A15).
    labels: PageLabels,
}

impl Document {
    pub(in crate::viewport) fn xfa_form(&self) -> Option<crate::engine::XfaForm> {
        self.reader.catalog.as_ref()?.xfa_form
    }

    pub(in crate::viewport) fn document_extras(&self) -> Option<(bool, bool)> {
        let catalog = self.reader.catalog.as_ref()?;
        (!catalog.extras_unknown).then_some((catalog.has_attachments, catalog.has_metadata))
    }

    fn appearance_on(&self, page: u32) -> u64 {
        self.changed_pages
            .get(&page)
            .map_or(self.appearance, |(_, digest)| *digest)
            .wrapping_add(self.font_redraws.get(&page).copied().unwrap_or(0))
    }

    /// Asks for a page once more when the engine has the installed fonts. Its picture stays until
    /// then. Other tiles of that picture, or an edit, find another one wanted by now.
    fn redraw_with_fonts(
        &self,
        key: &TileKey,
        fonts: crate::engine::FontsReady,
        cx: &mut Context<Viewer>,
    ) {
        let (id, page, lacking) = (self.id, key.page, key.appearance);
        cx.spawn(async move |this, cx| {
            let _ = fonts.await;
            let _ = this.update(cx, |viewer, cx| {
                if let Some(doc) = viewer.document.as_mut().filter(|doc| doc.id == id)
                    && doc.appearance_on(page) == lacking
                {
                    *doc.font_redraws.entry(page).or_default() += 1;
                    doc.preview_warm_failed_pages.remove(&page);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn idle_preview_key(&self, page: u32) -> Option<TileKey> {
        let (width, height, scale, rotation) =
            idle_preview_raster(*self.pages.get(page as usize - 1)?)?;
        Some(TileKey {
            document: self.id,
            revision: self.revision.clone(),
            exact_placement: false,
            appearance: self.appearance,
            page,
            rotation,
            scale: scale.to_bits(),
            raster: (width, height),
            rect: [0, 0, width, height],
        })
    }

    /// A page the idle warm must not draw: no raster for it, or already refused.
    fn preview_refused(&self, page: u32) -> bool {
        self.idle_preview_key(page)
            .is_none_or(|key| self.tiles.refused(&key))
    }

    /// A page the idle warm skips during this open pass: write already pending,
    /// write failed/refused on disk, or render permanently refused.
    fn preview_skip_warm(&self, page: u32) -> bool {
        self.preview_writing_pages.contains(&page)
            || self.preview_warm_failed_pages.contains(&page)
            || self.preview_refused(page)
    }

    fn set_edits(&mut self, edits: PilotEdit) {
        // The labels the document's history holds, once read: an edit, an Undo or a linked view's
        // change shows here (M18).
        if let Some(ranges) = &edits.metadata().labels {
            self.labels = PageLabels::from_ranges(ranges, self.pages.len());
        }
        self.edits = Some(edits);
        self.refresh_slices(None);
    }

    fn refresh_slices(&mut self, hide: Option<&[String]>) {
        self.hidden = hide.unwrap_or_default().to_vec();
        self.update_slices();
    }

    fn update_slices(&mut self) {
        if self.stale() {
            return;
        }
        let pictures = self.pictures.borrow();
        let drawn = |entity: &crate::history::annotations::Entity| {
            entity.kind != crate::history::annotations::Kind::PlacedImage || pictures.holds(entity)
        };
        self.previews = self
            .edits
            .as_ref()
            .map(PilotEdit::appearances)
            .unwrap_or_default();
        self.changed_pages = self
            .edits
            .iter()
            .flat_map(|edits| edits.displays(Some(&self.hidden), &drawn))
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
        partial: bool,
        ledger: &mut Ledger,
    ) -> Result<Option<TileKey>, Error> {
        match self.tiles.delivered(generation, true, ledger) {
            Delivery::Ready(key) => {
                if partial {
                    self.tiles.note_damaged(&key);
                }
                let prepared = if key.rect[2] == width && key.rect[3] == height {
                    image::RgbaImage::from_raw(width, height, pixels)
                        .ok_or_else(|| {
                            Error::new("protocol", "a tile payload does not match its size")
                        })
                        .and_then(|buffer| {
                            page_picture(buffer)
                                .ok_or_else(|| Error::new("memory", "cannot prepare page picture"))
                        })
                } else {
                    Err(Error::new(
                        "protocol",
                        "a tile does not have the requested size",
                    ))
                };
                match prepared {
                    Ok(image) => {
                        self.tiles.uploaded(&key, image, ledger);
                        Ok(Some(key))
                    }
                    Err(error) => {
                        if error.code == "memory" && self.tiles.discard_optional_ready(&key, ledger)
                        {
                            return Ok(None);
                        }
                        self.tiles.discard_ready(&key, ledger);
                        Err(error)
                    }
                }
            }
            // The reader matched the reply to its request. Without a slot here, a restart
            // dropped it, and the cells after the first of a row can still follow.
            Delivery::Stale | Delivery::Unexpected => Ok(None),
        }
    }
}

#[derive(Clone)]
enum Source {
    Pdf(Value),
    Djvu(Djvu),
}

#[expect(clippy::disallowed_types, reason = "to move: waiting")]
pub(crate) use crate::ui::motion::DelayedLoading;
#[cfg(test)]
thread_local! {
    /// A file a tab reads now never answers, as on a drive that is waking up.
    pub(crate) static SLOW_FILES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
#[cfg(test)]
pub(crate) use crate::ui::motion::{LOADING_REVEAL_DELAY, NO_LOADING_INDICATORS};

impl Source {
    fn unavailable(&self, page: usize) -> bool {
        matches!(self, Self::Djvu(view) if view.unavailable(page as u32))
    }
}

fn page_boxes_from_sizes(sizes: &engine::PageSizes) -> Vec<PageBox> {
    sizes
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
        .collect()
}

pub struct Opened {
    grant: Grant,
    lease: Option<Arc<crate::store::lease::ReadLease>>,
    path: PathBuf,
    revision: String,
    pages: Vec<PageBox>,
    reader: Arc<reader::Reader>,
    source: Source,
    /// For the edits of a PDF. None where the view shares those of another one.
    file: Option<OpenedFile>,
}

impl Document {
    /// The grant and working read lease of the exact revision this view opened.
    pub(super) fn revision_authority(
        &self,
    ) -> (Grant, Option<Arc<crate::store::lease::ReadLease>>) {
        (self.grant.clone(), self.lease.clone())
    }
}

impl Opened {
    /// Linked views use one prepared reader and one editing handle.
    pub(crate) fn for_view(&mut self) -> Self {
        Self {
            grant: self.grant.clone(),
            lease: self.lease.clone(),
            path: self.path.clone(),
            revision: self.revision.clone(),
            pages: self.pages.clone(),
            reader: self.reader.clone(),
            source: self.source.clone(),
            file: self.file.take(),
        }
    }

    pub fn grant(&self) -> &Grant {
        &self.grant
    }

    #[cfg(test)]
    pub(crate) fn lease(&self) -> Option<&Arc<crate::store::lease::ReadLease>> {
        self.lease.as_ref()
    }

    pub(crate) fn open(
        path: PathBuf,
        edits: Option<PathBuf>,
        readers: Readers,
        lease: Option<Arc<crate::store::lease::ReadLease>>,
    ) -> Result<Self, Error> {
        Self::from_grant(Grant::acquire(path)?, edits, readers, lease)
    }

    pub(crate) fn from_grant(
        grant: Grant,
        edits: Option<PathBuf>,
        readers: Readers,
        lease: Option<Arc<crate::store::lease::ReadLease>>,
    ) -> Result<Self, Error> {
        if let Some(lease) = &lease
            && lease.path != grant.path
        {
            return Err(Error::new("revision", "The working revision changed"));
        }
        let path = grant.path.clone();
        if grant.is_empty() && !grant.is_djvu() {
            return Err(Error::new("empty-pdf", "PDF is empty"));
        }
        // Pin the session to the length and modification time at open.
        // The engine fences its open handle on the same pair.
        let revision = engine::file_revision(&path)?;
        let slice = match edits {
            None => json!({"intent": "display"}),
            Some(_) if grant.is_djvu() => {
                return Err(Error::new("edits", "Edits require a PDF"));
            }
            Some(file) => {
                let bytes = fs::read(file).map_err(|error| Error::new("edits", error))?;
                serde_json::from_slice(&bytes).map_err(|error| Error::new("edits", error))?
            }
        };
        let found = readers.find(&grant, &revision);
        #[cfg(test)]
        let found = found.or_else(|| readers.open_fixture(&grant, &revision));
        let (reader, lease) = if let Some(reader) = found {
            let lease = lease.or_else(|| reader.lease().filter(|held| held.path == grant.path));
            (reader, lease)
        } else {
            let (djvu, pages, viewport_pages, catalog, session) = if grant.is_djvu() {
                let opened = djvu::open(path.clone(), revision.clone(), Duration::from_secs(60))?;
                let (mut view, pages) = Djvu::new(opened.document)?;
                view.components = opened
                    .grants
                    .into_iter()
                    .map(|component| {
                        let fact = crate::store::witness::path_fact(&component.path)?
                            .ok_or_else(|| Error::new("component", "Missing DjVu component"))?;
                        Ok((component, fact))
                    })
                    .collect::<Result<_, Error>>()?;
                view.outline = opened.outline.map(Arc::new);
                (Some(view), pages, Arc::from([]), None, opened.session)
            } else {
                // Single owner for opening geometry: read exact page sizes,
                // catalog (/OpenAction, /PageLabels), and start the view
                // session in parallel so the first page-shaped frame uses the
                // final layout with no provisional-size zoom jump.
                let (sizes, catalog, session) = thread::scope(|scope| {
                    // Without a thread each one is read here instead, after the sizes.
                    let read_catalog = || engine::read_pdf_catalog(&path).ok();
                    let catalog =
                        worker::builder("evb-open-catalog").spawn_scoped(scope, read_catalog);
                    let session = worker::builder("evb-open-session")
                        .spawn_scoped(scope, || Session::open(path.clone(), revision.clone()));
                    let sizes = engine::read_page_sizes(&path)
                        .map_err(|error| application::pdf_open_error(&path, error));
                    let catalog = match catalog {
                        Ok(thread) => thread.join().ok().flatten(),
                        Err(_) => read_catalog(),
                    };
                    let session = session.ok().and_then(|thread| thread.join().ok());
                    (sizes, catalog, session)
                });
                let sizes = sizes?;
                let viewport_pages: Arc<[u32]> = sizes
                    .pages
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, page)| page.has_viewport.then_some(idx as u32))
                    .collect();
                let pages = page_boxes_from_sizes(&sizes);
                let session = match session {
                    Some(result) => result?,
                    None => Session::open(path.clone(), revision.clone())?,
                };
                (None, pages, viewport_pages, catalog, session)
            };
            grant.recheck()?;
            let reader = readers.register(
                grant.clone(),
                revision.clone(),
                pages,
                viewport_pages,
                catalog,
                djvu,
                session,
                lease.clone(),
            )?;
            (reader, lease)
        };
        let source = reader.djvu.clone().map_or(Source::Pdf(slice), Source::Djvu);
        let pages = reader.pages();
        let file = matches!(source, Source::Pdf(_))
            .then(|| OpenedFile::open(&path))
            .flatten();
        grant.recheck()?;
        Ok(Self {
            grant,
            lease,
            path,
            revision,
            pages,
            reader,
            source,
            file,
        })
    }
}

impl Opened {
    /// Has the engine read the page a plain open shows first: where the reader left it, or where the
    /// document opens itself.
    pub(crate) fn prepare_first_page(&self, recent: &[crate::workspace::recent::Entry]) {
        let Source::Pdf(slice) = &self.source else {
            return;
        };
        let count = self.pages.len();
        let page = crate::workspace::recent::Recent::view(recent, &self.path)
            .filter(|view| view.fits(count))
            .map(|view| view.current_page)
            .or_else(|| self.reader.catalog.as_ref()?.opening_page(count))
            .unwrap_or(1);
        self.reader.prepare_page(page as u32, slice.clone());
    }
}

/// One page as this frame paints it.
#[derive(Clone)]
struct Placed {
    page: usize,
    /// Top-left in viewport device pixels.
    origin: (i64, i64),
    raster: (u32, u32),
    scale: f64,
    rotation: u16,
    /// The part of the raster between hidden margins. None: all of it.
    part: Option<[i64; 4]>,
}

impl Placed {
    fn viewport_rect(&self, viewport: (f64, f64), scale: f64) -> [i64; 4] {
        let (x, y) = self.origin;
        let [l, t, r, b] = self.paper();
        [
            l.max(-x),
            t.max(-y),
            r.min((viewport.0 * scale).ceil() as i64 - x),
            b.min((viewport.1 * scale).ceil() as i64 - y),
        ]
    }

    fn paper(&self) -> [i64; 4] {
        let (w, h) = self.raster;
        self.part.unwrap_or([0, 0, w.into(), h.into()])
    }

    /// Where the page is seen in a window, with the page area at `area`.
    fn seen(&self, area: Point<Pixels>, scale_factor: f32) -> Bounds<Pixels> {
        let [l, t, r, b] = self.paper();
        let logical = |v: i64| px(v as f32 / scale_factor);
        Bounds::new(
            area + point(logical(self.origin.0 + l), logical(self.origin.1 + t)),
            size(logical(r - l), logical(b - t)),
        )
    }
}

/// Exact-row and UI layout/plan counters from the most recent `prepare()` pass
/// for tests and the scroll frame log (not a user setting).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct FrameCounts {
    /// Exact visible tile rows ready before any suppression.
    pub(super) ready_rows: usize,
    /// Exact visible tile rows actually painted.
    pub(super) painted_rows: usize,
    /// Seconds spent in UI layout (`fit`, `place`) and tile `plan`.
    pub(super) layout_plan_secs: f64,
}

/// What the canvas paints this frame, in window logical pixels.
#[derive(Default)]
struct Frame {
    /// The committed page scale: the page shadow scales with it (#2516).
    zoom: f32,
    pages: Vec<Bounds<Pixels>>,
    /// Faint page labels for unloaded page shells (`PageReveal::Shell`, D44)
    /// so a page waiting on tiles is never mistaken for a blank book page.
    shell_labels: Vec<(Bounds<Pixels>, gpui::SharedString)>,
    refused: Vec<(TileKey, Bounds<Pixels>)>,
    /// Pages that are painted, but miss rows of a damaged picture.
    damaged: Vec<(u32, Bounds<Pixels>)>,
    images: Vec<(Bounds<Pixels>, Arc<RenderImage>, Option<TileKey>)>,
    /// With hidden margins, the part of its page each of `images` is seen in.
    clips: Vec<Bounds<Pixels>>,
    /// Unsaved highlights, already multiplied into `images`: only bare paper still needs them.
    highlights: Vec<annotations::PageMark>,
    /// `images` show the page before a turn. Everything placed by the new
    /// page's geometry (marks, annotations, notices) waits for its picture.
    /// A held zoom leaves this unset: its marks are placed on the shown picture.
    held: bool,
    /// The rectangle being dragged out.
    area: Option<Bounds<Pixels>>,
    /// A visible page still waits for its sharp picture.
    waiting: bool,
    /// Tiles in sight without their sharp picture.
    missing: usize,
    /// Exact-row and UI layout/plan counters for this frame.
    counts: FrameCounts,
    /// Missing pages whose picture was suppressed to a neutral sheet this frame.
    suppressed_pages: Vec<usize>,
    /// Merged logical bounds of painted sharp rows for partially revealed sharp pages.
    painted_clips: Vec<(usize, Vec<Bounds<Pixels>>)>,
    /// The floating page-number overlay while pages pass too fast to draw.
    strip: Option<quiet::Strip>,
}

/// Merges touching or overlapping tile rects into disjoint window-space bands.
fn merge_painted_rects(rects: &mut Vec<Bounds<Pixels>>) {
    if rects.len() <= 1 {
        return;
    }
    rects.sort_by(|a, b| {
        f32::from(a.origin.y)
            .total_cmp(&f32::from(b.origin.y))
            .then_with(|| f32::from(a.origin.x).total_cmp(&f32::from(b.origin.x)))
    });
    let eps = px(0.5);
    let mut horiz: Vec<Bounds<Pixels>> = Vec::with_capacity(rects.len());
    for rect in rects.drain(..) {
        if let Some(last) = horiz.last_mut()
            && (last.origin.y - rect.origin.y).abs() <= eps
            && (last.bottom() - rect.bottom()).abs() <= eps
            && rect.origin.x <= last.right() + eps
        {
            let right = last.right().max(rect.right());
            last.size.width = right - last.origin.x;
        } else {
            horiz.push(rect);
        }
    }
    for rect in horiz {
        if let Some(last) = rects.last_mut()
            && (last.origin.x - rect.origin.x).abs() <= eps
            && (last.right() - rect.right()).abs() <= eps
            && rect.origin.y <= last.bottom() + eps
        {
            let bottom = last.bottom().max(rect.bottom());
            last.size.height = bottom - last.origin.y;
        } else {
            rects.push(rect);
        }
    }
}

/// Visible intersection of a page shell and the canvas area, returning `None`
/// when the visible strip is too narrow or short to hold a faint page label.
fn visible_shell_rect(page: Bounds<Pixels>, area: Bounds<Pixels>) -> Option<Bounds<Pixels>> {
    let left = page.left().max(area.left());
    let top = page.top().max(area.top());
    let right = page.right().min(area.right());
    let bottom = page.bottom().min(area.bottom());
    let width = right - left;
    let height = bottom - top;
    (width >= px(32.0) && height >= px(24.0))
        .then(|| Bounds::new(point(left, top), size(width, height)))
}

fn paint_shell_page_label(
    page: Bounds<Pixels>,
    area: Bounds<Pixels>,
    label: &gpui::SharedString,
    window: &mut Window,
    cx: &mut gpui::App,
) {
    let Some(visible) = visible_shell_rect(page, area) else {
        return;
    };
    let font_size =
        px((f32::from(visible.size.width.min(visible.size.height)) * 0.12).clamp(18.0, 48.0));
    let line_height = font_size * 1.2;
    let mut font = window.text_style().font();
    font.weight = gpui::FontWeight::MEDIUM;
    let run = gpui::TextRun {
        len: label.len(),
        font,
        #[expect(clippy::disallowed_methods, reason = "document: colour")]
        color: hsla(0.0, 0.0, 0.42, 0.24),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let shaped = window
        .text_system()
        .shape_line(label.clone(), font_size, &[run], None);
    let origin = point(
        visible.origin.x + (visible.size.width - shaped.width) * 0.5,
        visible.origin.y + (visible.size.height - line_height) * 0.5,
    );
    let _ = shaped.paint(origin, line_height, gpui::TextAlign::Left, None, window, cx);
}

/// The images as one element, as GPUI fades elements but not single images.
fn fading_picture(
    opacity: f32,
    images: StretchedImages,
    area: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut gpui::App,
) -> gpui::AnyElement {
    let mut picture = div()
        .size_full()
        .opacity(opacity)
        .child(
            canvas(
                |_, _, _| {},
                move |_, _, window, _| {
                    for (bounds, image) in images {
                        let _ = paint_page_picture(window, bounds, Corners::default(), image);
                    }
                },
            )
            .size_full(),
        )
        .into_any_element();
    picture.prepaint_as_root(area.origin, area.size.into(), window, cx);
    picture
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

/// A jump can mark one leaf while its reading edge lies on the other.
#[derive(Clone, Copy, Debug, PartialEq)]
struct NavigationTarget {
    page: usize,
    anchor: Anchor,
    keep: [bool; 2],
}

impl From<Anchor> for NavigationTarget {
    fn from(anchor: Anchor) -> Self {
        Self {
            page: anchor.page,
            anchor,
            keep: [false; 2],
        }
    }
}

pub struct Viewer {
    controls: controls::Controls,
    editor: editor::Editor,
    link_tip: link_tip::LinkTip,
    pilot: Option<pilot::Pilot>,
    focus: FocusHandle,
    options: Options,
    ledger: Ledger,
    document: Option<Document>,
    /// Tiles of closed documents still draining out of the renderer.
    closing: Vec<Tiles<Arc<RenderImage>>>,
    /// Rotated stand-ins of closed sessions and placed pictures no longer painted, awaiting
    /// `window.drop_image`.
    retired_stand_ins: Vec<Arc<RenderImage>>,
    owner_window: gpui::AnyWindowHandle,
    #[cfg(test)]
    pub(super) dropped_image_ptrs: Vec<usize>,
    multiplied: annotations::Multiplied,
    label_pictures: annotations::LabelPictures,
    status: Status,
    continuous: bool,
    view_mode: layout::ViewMode,
    /// Explicit reading order for this view. Otherwise follow the file.
    right_to_left: Option<bool>,
    margins: margins::Margins,
    equalize_widths: bool,
    zoom: Zoom,
    rotation: u16,
    scroll: Scroll,
    /// Last committed scroll position, used to derive scroll direction and motion.
    last_scroll: Scroll,
    /// A facing spread can tie, and a low bookmark can show more of the next
    /// page. Keep the requested page until the reader moves away.
    jump_landing: Option<usize>,
    /// Last non-zero scroll direction `(x, y)` (`-1`, `0`, `+1`) for read-ahead (V-R04).
    scroll_dir: (i8, i8),
    /// The page the indicator shows; in single mode the page shown.
    page: usize,
    /// Cached per-document metrics and `Arc<Geometry>` (V-R12, L06).
    layout_cache: std::cell::RefCell<layout::LayoutCache>,
    /// The geometry of the last frame, the source of every anchor.
    geometry: Option<Arc<Geometry>>,
    /// Elapsed milliseconds of the most recent `prepare()` pass (V-R12 telemetry).
    last_prepare_ms: f64,
    /// Exact-row and UI layout/plan counters from the most recent `prepare()` pass.
    last_frame_counts: FrameCounts,
    /// Committed reading anchor preserved across a resize burst so intermediate
    /// clamps near the end of a document do not drift the reading point (L03). Its page is the
    /// document's.
    resize_anchor: Option<Anchor>,
    viewport: (f64, f64),
    scale_factor: f32,
    /// Window origin of the page area, logical.
    origin: (f32, f32),
    /// One ID per tile or text request, even within an unchanged plan.
    tile_request_id: u64,
    generation: u64,
    planned: Vec<TileKey>,
    wheel: wheel::Stream,
    gesture: Option<ZoomGesture>,
    /// Zoom began without a complete old frame: suppress stretched stand-ins until sharp rows arrive.
    zoom_waiting_sharp: bool,
    /// The page area in the frame on screen, which a pinch must be over.
    page_hitbox: Option<Hitbox>,
    /// The text of the page under the mouse, so that the cursor changes over it without a redraw.
    text_hitboxes: Vec<Hitbox>,
    /// The cursor last shown over the page. It stays until the page under a still mouse is read.
    page_cursor: Cell<Option<gpui::CursorStyle>>,
    entry: page_entry::PageEntry,
    log: Option<Rc<crate::workspace::session::Trace>>,
    observations: interactions::Observations,
    last_input: Instant,
    rested: bool,
    rested_unavailable: bool,
    painted_frames: u64,
    next_document: u64,
    script: std::collections::VecDeque<Step>,
    /// A script step is pending: wait for its rest or drain.
    stepping: bool,
    /// Toolbar controls in window logical pixels, for the lanes' pointer.
    buttons: Vec<(&'static str, Bounds<Pixels>)>,
    /// On-page image controls and note window bounds, logged with the toolbar's (M17).
    edit_buttons: Vec<(&'static str, Bounds<Pixels>)>,
    /// Annotations panel inspector control bounds, for the diagnostic log.
    style_buttons: Vec<(&'static str, Bounds<Pixels>)>,
    /// The annotations panel's rows by annotation, for the diagnostic log.
    note_bounds: std::collections::BTreeMap<String, (Bounds<Pixels>, usize)>,
    /// Sidebar search controls in window logical pixels, for the lanes (M16).
    sidebar_bounds: std::collections::BTreeMap<&'static str, Bounds<Pixels>>,
    /// The last frame gave bytes back: refused tiles may fit now.
    released: bool,
    /// Read-ahead tiles of the last plan, just past the viewport.
    ahead: Vec<TileKey>,
    /// Prefix needed for the next view. Farther rows are speculative.
    near_ahead: usize,
    /// Render-overscan rail thumbnails of the last plan (SB-T5).
    rail_overscan: Vec<TileKey>,
    reading: bookmarks::ReadingPlace,
    quiet: quiet::Quiet,
    hand: bool,
    #[cfg(test)]
    render_count: Rc<Cell<usize>>,
    #[cfg(test)]
    preview_ram_decodes: Cell<usize>,
    #[cfg(test)]
    shared_changed_count: Rc<Cell<usize>>,
    #[cfg(test)]
    scan_progress_notify_count: Rc<Cell<usize>>,
    drag: Option<Drag>,
    /// A middle or Cmd/Ctrl press on a link, waiting to open it in a new tab on release.
    link_tab_press: Option<(
        crate::selection::layer::LinkTarget,
        MouseButton,
        Point<Pixels>,
    )>,
    /// What the next drag over an area is for: `ZoomToArea` or `SelectDrawings`.
    area: Option<Action>,
    /// The press that is down began on a form field, with nothing else there to use it.
    form_press: Option<(u64, Point<Pixels>)>,
    capture: capture::Capture,
    rail: thumbnails::Rail,
    /// The text review beside the pages (A25).
    review: review::Review,
    /// The scan cleanup workspace in place of the pages (A22).
    scan: scan::Workspace,
    /// The active export of this view and its result.
    export: export::Export,
    inserting: Option<pages::Inserting>,
    /// This reader as a tab of its window (M14).
    tab: tab::Tab,
    /// What is open in the window this view is in.
    pub(crate) sides: tab::Sides,
    /// Whether this view is currently the active (shown) tab in its workspace pane.
    /// Standalone views stay `true`; `WorkspaceWindow::reconcile_tab_lifecycle`
    /// keeps workspace tabs in sync so hidden tabs never emit false render stalls.
    pane_visible: bool,
    /// See `release_later`.
    release_task: Option<Task<()>>,
    tidy_task: Option<Task<()>>,
    /// G08: whether the pages on screen came to rest, and why not.
    health: health::Health,
    /// The pane this view fills, set by its host before each render.
    pane: gpui::Size<Pixels>,
    /// The zoom and page the toolbar shows.
    #[cfg(test)]
    drawn_place: (String, (f64, f64)),
    /// Shared 300 ms reveal-delay trackers so fast loads and saves never flash indicators.
    #[expect(clippy::disallowed_types, reason = "to move: waiting")]
    opening_delay: DelayedLoading,
    #[expect(clippy::disallowed_types, reason = "to move: waiting")]
    busy_loading: DelayedLoading,
    #[expect(clippy::disallowed_types, reason = "to move: waiting")]
    working_loading: DelayedLoading,
    #[expect(clippy::disallowed_types, reason = "to move: waiting")]
    tab_busy_loading: DelayedLoading,
    #[expect(clippy::disallowed_types, reason = "to move: waiting")]
    review_loading: DelayedLoading,
    #[expect(clippy::disallowed_types, reason = "to move: waiting")]
    search_loading: DelayedLoading,
    #[expect(clippy::disallowed_types, reason = "to move: waiting")]
    scan_choices_loading: DelayedLoading,
    notes_import: crate::ui::Kept<(u64, u64, bool), ()>,
    bookmarks_load: crate::ui::Kept<(u64, u64, bool), ()>,
    /// The complete frame on screen, kept for the next page turn or zoom.
    last_complete_frame: Option<HeldFrame>,
    /// The picture before a page turn, zoom or view mode change, shown until
    /// the new view is complete, cannot be drawn, or a page turn's limit passes.
    page_turn_hold: Option<PageTurnHold>,
    /// Search marks the last paint drew.
    #[cfg(test)]
    painted_marks: usize,
    /// One-based pages whose GPUI-painted annotations were drawn on the last paint.
    #[cfg(test)]
    painted_annotation_pages: Vec<usize>,
    /// Resize handles drawn by `outline` on the last paint.
    #[cfg(test)]
    painted_resize_handles: std::cell::RefCell<Vec<[f64; 2]>>,
}

/// How long a turn may keep the previous page. A heavy scan can take seconds,
/// while the page number already belongs to the new page.
pub(crate) const PAGE_TURN_HOLD_LIMIT: Duration = Duration::from_secs(1);

#[derive(Clone)]
struct HeldBefore {
    zoom: Zoom,
    scroll: Scroll,
    geometry: Arc<Geometry>,
    scale_factor: f32,
    focus: (f64, f64),
    page: usize,
}

struct ZoomGesture {
    settles: Option<Instant>,
    _wake: Task<()>,
    sample: Option<(HeldBefore, Vec<Placed>)>,
}

enum HoldKind {
    Turn(bool), // same_page
    Zoom(HeldBefore),
}

struct PageTurnHold {
    frame: HeldFrame,
    kind: HoldKind,
    /// The search matches on this picture: page-space quads, and whether each is the current one.
    /// The new view's text replaces the old page's, so they are taken as the hold begins.
    marks: Vec<(Placement, Vec<[f64; 8]>, bool)>,
    /// A press on the shown picture keeps it until the button goes up, so that
    /// neither a click nor a drag changes its place under the pointer.
    pressed: bool,
    /// Started by the first paint of a page turn hold; zoom holds never expire by timer.
    deadline: Option<Task<()>>,
}

impl PageTurnHold {
    pub(in crate::viewport) fn interactive(&self) -> bool {
        !matches!(self.kind, HoldKind::Turn(false))
    }

    fn show(&self, frame: &mut Frame) {
        frame.held = !self.interactive();
        let hold = &self.frame;
        frame.zoom = hold.zoom;
        frame.pages = hold.pages.clone();
        frame.clips = hold.clips.clone();
        frame.images = hold
            .images
            .iter()
            .map(|(b, img)| (*b, Arc::clone(img), None))
            .collect();
        frame.shell_labels.clear();
        frame.suppressed_pages.clear();
        frame.painted_clips.clear();
        frame.counts.painted_rows = 0;
    }

    fn zoom_before(&self) -> Option<&HeldBefore> {
        if let HoldKind::Zoom(b) = &self.kind {
            Some(b)
        } else {
            None
        }
    }

    /// Keep the picture at its painted position until the new fit and origin are ready together.
    /// A display change still preserves its physical size.
    fn rescale(&mut self, sf: f32) {
        let (origin, old_sf) = (self.frame.origin, self.frame.scale_factor);
        if old_sf == sf {
            return;
        }
        let k = old_sf / sf;
        let rect = |b: &mut Bounds<Pixels>| {
            let anchor = point(px(origin.0), px(origin.1));
            b.origin = anchor + (b.origin - anchor) * k;
            b.size = size(b.size.width * k, b.size.height * k);
        };
        let place = |p: &mut Placement| {
            rect(&mut p.bounds);
            let r = f64::from(k);
            p.matrix[..4].iter_mut().for_each(|e| *e *= r);
            p.matrix[4] = f64::from(origin.0) + (p.matrix[4] - f64::from(origin.0)) * r;
            p.matrix[5] = f64::from(origin.1) + (p.matrix[5] - f64::from(origin.1)) * r;
        };
        self.frame.pages.iter_mut().for_each(rect);
        self.frame.clips.iter_mut().for_each(rect);
        self.frame.images.iter_mut().for_each(|(b, _)| rect(b));
        self.frame.places.iter_mut().for_each(place);
        self.marks.iter_mut().for_each(|(p, _, _)| place(p));
        self.frame.zoom *= k;
        self.frame.scale_factor = sf;
    }
}

/// How long the sharp picture takes to replace a stretched thumbnail or quiet strip.
const SHARPEN_FADE: Duration = Duration::from_millis(120);

type StretchedImages = Vec<(Bounds<Pixels>, Arc<RenderImage>)>;

#[derive(Clone)]
struct HeldFrame {
    document_id: Option<u64>,
    zoom: f32,
    scale_factor: f32,
    origin: (f32, f32),
    keys: Vec<TileKey>,
    /// Where text, annotations and marks sit on this picture.
    places: Vec<Placement>,
    pages: Vec<Bounds<Pixels>>,
    clips: Vec<Bounds<Pixels>>,
    images: Vec<(Bounds<Pixels>, Arc<RenderImage>)>,
}

/// What the engine may be asked for now.
struct EngineAsks {
    /// Visible sharp page tiles in flight at once: the policy limit at reading
    /// speed, bounded to 1 while passing fast so passed pages are withdrawn
    /// and the current target still gets a coalesced request.
    pages: usize,
    /// Secondary and speculative work (read-ahead, automatic page text and
    /// whole-page underlays). Off while passing fast.
    speculative: bool,
    /// Page list pictures at a time.
    thumbnails: usize,
    /// Only the page list rows in view, but ahead of the page.
    rows_first: bool,
    /// How long the view has been left alone. Idle previews wait for this.
    idle: Option<Duration>,
}

/// Computes the aspect-preserving idle preview dimensions, scale, and intrinsic
/// page rotation for `page_box` so rotated and tall pages fit without cropping (R04.1).
fn idle_preview_raster(page_box: PageBox) -> Option<(u32, u32, f64, u16)> {
    const MAX_PREVIEW_HEIGHT_PX: u32 = 512;
    let (natural_w, natural_h) = page_box.turned_size(0);
    if natural_w <= 0.0 || natural_h <= 0.0 {
        return None;
    }
    let mut width = crate::preview_cache::PREVIEW_WIDTH_PX;
    let mut scale = f64::from(width) / natural_w;
    let mut height = (natural_h * scale).round().max(1.0) as u32;
    if height > MAX_PREVIEW_HEIGHT_PX {
        scale = f64::from(MAX_PREVIEW_HEIGHT_PX) / natural_h;
        height = MAX_PREVIEW_HEIGHT_PX;
        width = (natural_w * scale).round().max(1.0) as u32;
    }
    Some((width, height, scale, page_box.rotation % 360))
}

/// Expected ledger byte reservation for a cached preview produced by `idle_preview_raster`.
pub(super) fn idle_preview_bytes(page_box: PageBox) -> Option<u64> {
    let (w, h, _, _) = idle_preview_raster(page_box)?;
    Some(
        (u64::from(w) + 2)
            .saturating_mul(u64::from(h) + 2)
            .saturating_mul(4),
    )
}

impl Viewer {
    fn new(options: Options, tab_id: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let log = cx
            .global::<crate::workspace::session::Session>()
            .viewer_log
            .clone();
        let mut viewer = Self {
            controls: controls::Controls::new(cx),
            editor: editor::Editor::default(),
            link_tip: Default::default(),
            pilot: options.pilot.then(|| pilot::Pilot::start(window, cx)),
            // The workspace focuses the selected tab. A new view can also open behind it.
            focus: cx.focus_handle().tab_stop(true),
            options: options.clone(),
            ledger: Self::join_pool(&options, cx),
            document: None,
            closing: Vec::new(),
            retired_stand_ins: Vec::new(),
            owner_window: window.window_handle(),
            #[cfg(test)]
            dropped_image_ptrs: Vec::new(),
            multiplied: Default::default(),
            label_pictures: Default::default(),
            status: Status::Empty,
            continuous: true,
            view_mode: layout::ViewMode::Single,
            right_to_left: None,
            margins: Default::default(),
            equalize_widths: false,
            zoom: Zoom::FitWidth,
            rotation: 0,
            scroll: Scroll::default(),
            last_scroll: Scroll::default(),
            jump_landing: None,
            scroll_dir: (0, 0),
            page: 1,
            layout_cache: std::cell::RefCell::new(layout::LayoutCache::default()),
            geometry: None,
            last_prepare_ms: 0.0,
            last_frame_counts: FrameCounts::default(),
            resize_anchor: None,
            viewport: (0.0, 0.0),
            scale_factor: window.scale_factor(),
            origin: (0.0, TOOLBAR),
            tile_request_id: 1u64 << 63,
            generation: 0,
            planned: Vec::new(),
            wheel: wheel::Stream::default(),
            gesture: None,
            zoom_waiting_sharp: false,
            page_hitbox: None,
            text_hitboxes: Vec::new(),
            page_cursor: Cell::new(None),
            entry: Default::default(),
            log,
            observations: Default::default(),
            last_input: Instant::now(),
            rested: false,
            rested_unavailable: false,
            painted_frames: 0,
            next_document: 0,
            script: options.script.iter().copied().collect(),
            stepping: false,
            buttons: Vec::new(),
            edit_buttons: Vec::new(),
            style_buttons: Vec::new(),
            note_bounds: Default::default(),
            sidebar_bounds: Default::default(),
            health: Default::default(),
            released: false,
            tab: tab::Tab::default(),
            sides: Default::default(),
            pane_visible: true,
            release_task: None,
            tidy_task: None,
            ahead: Vec::new(),
            near_ahead: 0,
            rail_overscan: Vec::new(),
            reading: Default::default(),
            quiet: quiet::Quiet::default(),
            hand: false,
            #[cfg(test)]
            render_count: Rc::new(Cell::new(0)),
            #[cfg(test)]
            preview_ram_decodes: Cell::new(0),
            #[cfg(test)]
            shared_changed_count: Rc::new(Cell::new(0)),
            #[cfg(test)]
            scan_progress_notify_count: Rc::new(Cell::new(0)),
            drag: None,
            link_tab_press: None,
            area: None,
            form_press: None,
            capture: Default::default(),
            rail: thumbnails::Rail::default(),
            review: Default::default(),
            scan: Default::default(),
            export: Default::default(),
            inserting: None,
            pane: Default::default(),
            #[cfg(test)]
            drawn_place: Default::default(),
            opening_delay: Default::default(),
            busy_loading: Default::default(),
            working_loading: Default::default(),
            tab_busy_loading: Default::default(),
            review_loading: Default::default(),
            search_loading: Default::default(),
            scan_choices_loading: Default::default(),
            notes_import: crate::ui::Kept::new(),
            bookmarks_load: crate::ui::Kept::new(),
            last_complete_frame: None,
            page_turn_hold: None,
            #[cfg(test)]
            painted_marks: 0,
            #[cfg(test)]
            painted_annotation_pages: Vec::new(),
            #[cfg(test)]
            painted_resize_handles: std::cell::RefCell::new(Vec::new()),
        };
        viewer.tab.id = tab_id;
        viewer.scan_init_focus(window, cx);
        cx.on_focus(&viewer.focus, window, |_, _, cx| cx.notify())
            .detach();
        cx.on_blur(&viewer.focus, window, |viewer, _, cx| {
            viewer.entry.clear();
            viewer.cancel_capture(cx);
            viewer.scan_release_compare_original(cx);
            if let Some(doc) = &mut viewer.document {
                let _ = doc.text.leave_link();
            }
            cx.notify();
        })
        .detach();
        cx.observe_window_activation(window, |viewer, window, cx| {
            if !window.is_window_active() {
                viewer.cancel_pointer(cx);
            }
        })
        .detach();
        // Another window's share shrank or grew: let every window replan.
        cx.on_release(|viewer: &mut Self, cx| {
            viewer.retire_tab_images(cx);
            let line = json!({"event": "window-released", "ledger": viewer.ledger_json()});
            viewer.record(line);
            cx.refresh_windows();
        })
        .detach();
        viewer.watch_visibility_probe(cx);
        cx.observe_global::<Settings>(|viewer, cx| {
            let equalize = cx.global::<Settings>().active.equalize_page_widths;
            if equalize != viewer.equalize_widths {
                viewer.set_equalize_widths(equalize);
            }
            // Any Settings change (theme, language, scale, annotation colours,
            // equal widths) must invalidate `.cached()` inactive panes too.
            cx.notify();
        })
        .detach();
        cx.refresh_windows();
        viewer.defaults(cx);
        viewer.record(
            json!({"event": "start", "tile": viewer.options.tile, "policy": {
            "tier": viewer.ledger.pool().tier().map(Tier::name),
            "cpuBytes": viewer.ledger.policy().cpu_bytes, "gpuBytes": viewer.ledger.policy().gpu_bytes,
            "inFlight": viewer.ledger.policy().in_flight, "readAhead": viewer.ledger.policy().read_ahead,
            "thumbnailInFlight": viewer.ledger.policy().thumbnail_in_flight,
            "thumbnailOverscan": [viewer.ledger.policy().thumbnail_virtual_overscan_px, viewer.ledger.policy().thumbnail_render_overscan_px],
            "windows": viewer.ledger.pool().windows(), "share": viewer.ledger.share()}}),
        );
        viewer
    }

    /// Returns true when the view just went off screen.
    pub(crate) fn reconcile_visibility(&mut self, shown: bool, cx: &mut Context<Self>) -> bool {
        let resumed = !self.pane_visible && shown;
        if self.pane_visible != shown && self.in_all_search() {
            search_all::AllSearch::reconcile_consumers(cx);
        }
        let hidden = self.pane_visible && !shown;
        self.set_pane_visible(shown);
        if resumed {
            self.refresh_pdf(false, cx);
        }
        hidden
    }

    /// Gives back what the view does not need once it stayed hidden or at rest for a moment.
    /// `reader_too`: no other tab shows this document, so its reader lets go as well.
    pub(crate) fn release_later(&mut self, reader_too: bool, cx: &mut Context<Self>) {
        let hidden = !self.pane_visible;
        let wait = if hidden { HIDDEN_RELEASE } else { REST_RELEASE };
        self.release_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |viewer, cx| {
                if viewer.pane_visible == hidden || !(hidden || viewer.rested) {
                    return;
                }
                let scope = if hidden {
                    ReleaseScope::KeepShown
                } else {
                    ReleaseScope::KeepNear
                };
                let (_, mut retired) = viewer.release_for_memory(scope);
                if hidden && let Some(doc) = &mut viewer.document {
                    retired.extend(doc.tiles.release_textures(&mut viewer.ledger));
                }
                if retired.is_empty() {
                    // The memory of tiles that went while pages moved still waits for reuse.
                    crate::tiles::trim_allocator(cx);
                }
                viewer.drop_on_owner_window(retired, cx);
                if hidden && reader_too {
                    viewer.request_engine_release(false);
                }
            });
        }));
    }

    fn tidy_later(&mut self, cx: &mut Context<Self>) {
        if self.tidy_task.is_some() || !self.pane_visible {
            return;
        }
        self.release_task = None;
        self.tidy_task = Some(cx.spawn(async move |this, cx| {
            let mut wait = quiet::REST;
            loop {
                cx.background_executor().timer(wait).await;
                let next = this.update(cx, |v, cx| {
                    let now = cx.background_executor().now();
                    let left = v
                        .quiet
                        .moved
                        .and_then(|t| quiet::REST.checked_sub(now.duration_since(t)))
                        .filter(|w| !w.is_zero());
                    if left.is_some() {
                        return left;
                    }
                    v.tidy_task = None;
                    if !v.rested || !v.pane_visible {
                        return None;
                    }
                    v.schedule_preview_warm(crate::preview_cache::SIDEBAR_PREWARM_DELAY, cx);
                    v.release_later(false, cx);
                    None
                });
                let Ok(Some(left)) = next else { break };
                wait = left;
            }
        }));
    }

    pub(crate) fn set_pane_visible(&mut self, visible: bool) {
        if self.pane_visible == visible {
            return;
        }
        self.pane_visible = visible;
        if !visible {
            self.pause_pdf();
            self.drop_ocr_probe();
            self.health.clear_rest_watch();
            self.pause_task_manager_sampling();
            self.scan_clear_compare_original();
            self.rail.cancel_drag();
            self.scan.demand.clear();
        }
        if visible && !self.rested {
            // Reset the stall clock when a hidden tab returns to screen so time
            // spent unrendered in the background does not count as a render stall.
            self.last_input = Instant::now();
            self.health.reset_unrested_since(self.last_input);
        }
        if visible {
            // The wait for the loading mark starts when the tab is seen, not when it opened behind.
            self.opening_delay.clear();
        }
    }

    /// Snapshot of this viewer's open document and caches for Task Manager sampling.
    pub(crate) fn task_manager_doc_info(&self, cx: &gpui::App) -> Option<TaskManagerDocInfo> {
        let document = self.document.as_ref()?;
        let shared = self.shared().map(|s| s.read(cx));
        let document_key = shared.as_ref().map_or(document.id, |s| s.key);
        let mutating = shared.as_ref().is_some_and(|s| s.busy());
        Some(TaskManagerDocInfo {
            document_key,
            name: (shared.as_ref()).map_or_else(|| document.name.clone(), |s| s.name()),
            is_djvu: matches!(document.source, Source::Djvu(_)),
            page_count: document.pages.len(),
            current_page: self.page,
            path: document.path.clone(),
            reader_pid: document.reader.pid(),
            reader_active_requests: document.reader.active_requests(),
            mutating,
            tile_breakdown: document.tiles.memory_breakdown(),
            preview_memory_bytes: document.preview_cached_jpeg_bytes as u64,
            preview_disk_bytes: document
                .preview_cache
                .as_ref()
                .map_or(0, |cache| cache.disk_bytes()),
        })
    }

    /// Replaces the document's `evb-engine view` process. It only draws: the pictures on screen, the
    /// page, the zoom and the edits stay as they are.
    pub(crate) fn restart_page_reader(&self) {
        if let Some(document) = &self.document {
            document.reader.restart();
        }
    }

    pub(crate) fn reader_key(&self) -> Option<usize> {
        self.document
            .as_ref()
            .map(|doc| Arc::as_ptr(&doc.reader) as usize)
    }

    pub(crate) fn request_engine_release(&self, force: bool) -> bool {
        self.document
            .as_ref()
            .is_some_and(|doc| doc.session.release_when_idle(force).unwrap_or(false))
    }

    pub(crate) fn resume_speculative_read_ahead(&mut self, cx: &mut Context<Self>) {
        if self.pane_visible && self.document.is_some() {
            cx.notify();
        }
    }

    fn clear_document_preview_caches(doc: &mut Document) -> u64 {
        let freed = doc.preview_cached_jpeg_bytes as u64;
        doc.preview_cached_jpegs.clear();
        doc.preview_cached_jpeg_bytes = 0;
        doc.preview_refused_bytes.clear();
        if let Some(cache) = &mut doc.preview_cache
            && cache.is_in_memory()
        {
            *cache = Arc::new(crate::preview_cache::DocCache::in_memory());
            doc.preview_cached_pages.clear();
        }
        freed
    }

    // A detached tab will never paint in this window again. GPUI defers removal
    // of any atlas entry still used by the window's current frame.
    fn retire_tab_images(&mut self, cx: &mut gpui::App) {
        let images = std::mem::take(&mut self.retired_stand_ins);
        self.drop_on_owner_window(images, cx);
    }

    fn drop_on_owner_window(&self, images: Vec<Arc<RenderImage>>, cx: &mut gpui::App) {
        if images.is_empty() {
            return;
        }
        let owner = self.owner_window;
        cx.defer(move |cx| {
            let _ = owner.update(cx, |_, window, _| {
                for image in images {
                    let _ = window.drop_image(image);
                }
            });
            crate::tiles::trim_allocator(cx);
        });
    }

    /// Releases rebuildable tiles and caches according to `scope`, preserving
    /// page, zoom, running jobs, unsaved edits, and any active visible hold.
    pub(crate) fn release_for_memory(
        &mut self,
        scope: ReleaseScope,
    ) -> (u64, Vec<Arc<RenderImage>>) {
        if scope == ReleaseScope::KeepNear {
            let before = self.ledger.used();
            let row = if self.view_mode == layout::ViewMode::Single {
                1
            } else {
                2
            };
            let retired = self.document.as_mut().map_or_else(Vec::new, |doc| {
                let pages = || doc.tiles.viewport_plan().iter().map(|key| key.page);
                let (Some(first), Some(last)) = (pages().min(), pages().max()) else {
                    return Vec::new();
                };
                let near = first.saturating_sub(row)..=last.saturating_add(row);
                doc.tiles.release_left_behind(near, &mut self.ledger)
            });
            return (before.saturating_sub(self.ledger.used()), retired);
        }
        let keeps_visible = scope != ReleaseScope::DropAll;
        let keep_rail = scope == ReleaseScope::KeepShown;
        let (mut freed, mut retired) = (0u64, Vec::new());
        if !keeps_visible {
            if let Some(f) = self.last_complete_frame.take() {
                retired.extend(f.images.into_iter().map(|(_, i)| i));
            }
            if let Some(h) = self.page_turn_hold.take() {
                retired.extend(h.frame.images.into_iter().map(|(_, i)| i));
            }
            (self.gesture, self.zoom_waiting_sharp) = (None, false);
        }
        self.rail.stretched.clear();
        retired.extend(self.rail.stretched.left.drain(..).map(|(_, i)| i));
        self.scan.rail.stretched.clear();
        retired.extend(self.scan.rail.stretched.left.drain(..).map(|(_, i)| i));
        let before = self.ledger.used();
        for mut tiles in self.closing.drain(..) {
            retired.extend(tiles.release_hidden(&mut self.ledger));
        }
        freed = freed.saturating_add(before.saturating_sub(self.ledger.used()));
        if let Some(doc) = self.document.as_mut() {
            let before = self.ledger.used();
            if !keeps_visible {
                retired.extend(doc.rotated_stand_ins.drain().map(|(_, i)| i));
            }
            retired.append(&mut doc.dropped_stand_ins);
            (doc._preview_warm_task, doc.base_retry_task) = (None, None);
            if keeps_visible {
                let tiles = &mut doc.tiles;
                retired.extend(tiles.release_non_visible(&mut self.ledger, keep_rail, |_| false));
                let mut kept = doc.tiles.viewport_plan().to_vec();
                kept.extend(doc.tiles.base_plan().iter().cloned());
                doc.session.plan(&kept, None);
                self.planned = doc.tiles.viewport_plan().to_vec();
            } else {
                retired.extend(doc.tiles.release_hidden(&mut self.ledger));
                self.multiplied.clear();
                self.label_pictures.clear();
                self.planned.clear();
                self.rested = false;
                doc.session.plan(&[], None);
                if !self.pane_visible {
                    self.ledger.set_hidden(true);
                }
            }
            self.ahead.clear();
            self.rail_overscan.clear();
            freed = freed.saturating_add(before.saturating_sub(self.ledger.used()));
            if !keep_rail {
                freed = freed.saturating_add(Self::clear_document_preview_caches(doc));
            }
        }
        retired.append(&mut self.retired_stand_ins);
        let mut seen = std::collections::HashSet::with_capacity(retired.len());
        retired.retain(|img| seen.insert(Arc::as_ptr(img) as usize));
        retired.retain(|img| Arc::strong_count(img) == 1 && !self.holds_picture(img));
        (freed, retired)
    }

    /// Empties rebuildable page tiles, thumbnails, stand-ins, and preview caches without
    /// changing page, zoom, or unsaved edits. Returns the approximate bytes released.
    pub(crate) fn free_rebuildable_caches(
        &mut self,
        cx: &mut Context<Self>,
    ) -> (u64, Vec<Arc<RenderImage>>) {
        let (freed, retired) = self.release_for_memory(ReleaseScope::DropAll);
        self.controls.clear_caches();
        cx.notify();
        (freed, retired)
    }

    pub(crate) fn should_log_stall(&self, now: Instant) -> bool {
        self.pane_visible
            && !self.rested
            && self.document.is_some()
            && now.saturating_duration_since(self.last_input) > Duration::from_secs(4)
    }

    pub(crate) fn has_rested_document(&self) -> bool {
        let Some(document) = &self.document else {
            return false;
        };
        self.rested
            && !self.rested_unavailable
            && !document.source.unavailable(self.page)
            && !document.tiles.has_refusal_for_page(self.page as u32)
            && self.health.problem.is_none()
    }

    #[cfg(test)]
    pub(crate) fn rested_for_test(&self) -> bool {
        self.rested
    }

    #[cfg(test)]
    pub(crate) fn set_rested_for_test(&mut self, rested: bool) {
        self.rested = rested;
        if !rested {
            self.rested_unavailable = false;
        }
    }

    #[cfg(test)]
    pub(crate) fn backdate_last_input_for_test(&mut self, age: Duration) {
        self.last_input = Instant::now().checked_sub(age).unwrap_or_else(Instant::now);
    }

    fn join_pool(options: &Options, cx: &mut Context<Self>) -> Ledger {
        if !cx.has_global::<MemoryPool>() {
            let mode = crate::ledger::resources::start_mode();
            let host = options
                .memory
                .is_none()
                .then(crate::ledger::host_memory)
                .flatten();
            let available = options
                .memory
                .is_none()
                .then(crate::ledger::host_available_memory)
                .flatten();
            cx.set_global(MemoryPool(Pool::for_mode_with_available(
                mode,
                host,
                available,
                options.memory,
            )));
        }
        cx.global::<MemoryPool>().0.join()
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
            "settling": self.zoom_settling(),
        })
    }

    fn record(&mut self, mut line: Value) {
        if let Some(log) = &self.log {
            line["tab"] = json!(self.tab.id);
            log.record(line);
        }
    }

    fn input(&mut self, kind: &'static str, detail: Value) {
        self.observe_input(kind, &detail);
        self.last_input = Instant::now();
        self.rested = false;
        if let Some(doc) = self.document.as_mut() {
            doc._preview_warm_task = None;
        }
        self.record(json!({"event": "input", "kind": kind, "detail": detail}));
    }

    fn open(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.close(cx);
        self.start_open(path, cx);
    }

    /// Read the bytes without giving up this tab's owner (initial open or Retry).
    fn start_open(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.options.file = Some(path.clone());
        self.status = Status::Opening;
        self.observations = Default::default();
        self.view_event("opening");
        self.tab.record_recent = false;
        self.opening_delay.active(true, cx);
        self.next_document += 1;
        let id = self.next_document;
        if self.tab.picture_open.is_some()
            || (self.owner().is_none() && crate::pilot_edit::combine::is_image(&path))
        {
            self.restore_picture(cx);
            return;
        }
        #[cfg(test)]
        if SLOW_FILES.get() {
            cx.notify();
            return;
        }
        let edits = self.options.edits.clone();
        let readers = cx
            .global::<crate::workspace::session::Session>()
            .readers
            .clone();
        let lease = self
            .owner()
            .and_then(|owner| owner.read(cx).lease_for(&path));
        let retry = self.silent().is_some();
        let working_edits = self
            .shared()
            .filter(|_| retry && lease.is_some())
            .and_then(|owner| owner.read(cx).edits.clone());
        #[cfg(test)]
        let gate = readers.take_start_gate();
        let task = files::run(path.clone(), cx.background_executor(), move || {
            let grant = Grant::acquire(path)?;
            if lease.is_none()
                && grant
                    .format
                    .is_some_and(crate::pilot_edit::combine::image_format)
            {
                if retry {
                    return Err(Error::new("revision", "The linked document changed"));
                }
                return Ok(None);
            }
            let opened = Opened::from_grant(grant, edits, readers, lease)?;
            if retry && let Some(lease) = &opened.lease {
                if !working_edits
                    .as_ref()
                    .is_some_and(|edits| edits.holds_current_lease(lease))
                {
                    return Err(Error::new("revision", "The working revision changed"));
                }
                opened.grant.recheck()?;
            }
            Ok(Some(opened))
        });
        cx.spawn(async move |this, cx| {
            #[cfg(test)]
            if let Some(gate) = gate {
                let _ = gate.await;
            }
            let opened = task.await;
            let _ = this.update(cx, |viewer, cx| match opened.transpose() {
                Some(result) => viewer.opened(id, result, cx),
                None if id == viewer.next_document => viewer.restore_picture(cx),
                None => {}
            });
        })
        .detach();
        cx.notify();
    }

    fn opened(&mut self, id: u64, opened: Result<Opened, Error>, cx: &mut Context<Self>) {
        use crate::workspace::session;
        let (source, check) = match opened {
            Ok(candidate)
                if id == self.next_document
                    && self.implicit_open()
                    && candidate.lease.is_none()
                    && !candidate.grant.is_djvu()
                    // A new linked view can already prove its owner by the admitted grant.
                    && !self.joins_admitted_owner(candidate.grant(), cx) =>
            {
                let source = candidate.source.clone();
                match session::compare_opening(candidate, cx) {
                    Ok(check) => (source, check),
                    Err(candidate) => return self.finish_opened(id, Ok(*candidate), None, cx),
                }
            }
            other => return self.finish_opened(id, other, None, cx),
        };
        cx.spawn(async move |this, cx| {
            let result = check.await;
            let _ = this.update(cx, |viewer, cx| match result {
                Some((mut opened, proof)) => {
                    opened.source = source;
                    viewer.finish_opened(id, Ok(opened), Some(&proof), cx)
                }
                None => viewer.finish_opened(
                    id,
                    Err(Error::new("revision", "The file changed while opening")),
                    None,
                    cx,
                ),
            });
        })
        .detach();
    }

    fn finish_opened(
        &mut self,
        id: u64,
        opened: Result<Opened, Error>,
        digests: Option<&crate::workspace::session::Digests>,
        cx: &mut Context<Self>,
    ) {
        if id != self.next_document {
            return;
        }
        if !self.accept_drive_retry(&opened, digests, cx) {
            return;
        }
        let opened = opened.and_then(|opened| {
            let (session, pump) = self.pump(id, &opened.reader, cx)?;
            Ok((opened, session, pump))
        });
        let (
            Opened {
                grant,
                lease,
                path,
                revision,
                pages,
                reader,
                source,
                file,
            },
            session,
            pump,
        ) = match opened {
            Ok(opened) => opened,
            Err(error) => {
                // M18: a protected or damaged PDF opens through its own working copy.
                if self.prepare_open(&error, cx) {
                    return;
                }
                crate::app_log::error(&format!(
                    "document open failed: [{}] {}",
                    error.code, error.message
                ));
                if self.retained_output() {
                    // G08: the original failure surface owns Save As and the held document.
                    self.record(json!({"event": "open-failed", "error": error.to_string()}));
                    self.status = Status::Failed(error.to_string());
                } else {
                    let key =
                        application::open_error_key(&error.code, self.options.file.as_deref());
                    self.status = Status::Empty;
                    let path = self.owner().map_or_else(
                        || self.options.file.clone(),
                        |owner| Some(owner.read(cx).destination()),
                    );
                    self.report_open_failure(key, path, cx);
                }
                self.controls.recent_click = None;
                self.view_event("open-failed");
                self.open_failed(cx);
                cx.notify();
                return;
            }
        };
        self.planned.clear();
        if crate::workspace::session::logging(cx) {
            crate::workspace::session::log(
                json!({"event":"reader-attached", "tab":self.tab.id, "pid":session.process_id()}),
                cx,
            );
        }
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
        let search_path = path.clone();
        let edits = (matches!(source, Source::Pdf(_))
            && self.options.edits.is_none()
            && self.options.script.is_empty())
        .then(|| {
            PilotEdit::on(
                path,
                cx.global::<crate::workspace::session::Session>()
                    .store
                    .clone(),
                file,
            )
        });
        // The view joins its shared document only further down.
        let preview_cache = self
            .owner()
            .is_some_and(|shared| shared.read(cx).protected)
            .then(|| Arc::new(crate::preview_cache::DocCache::in_memory()));
        let preview_init_task = if preview_cache.is_none()
            && matches!(source, Source::Pdf(_))
            && !pages.is_empty()
            && self.ledger.policy().read_ahead
            && crate::jobs::host_tier() != crate::jobs::HostTier::Low
            && self.options.script.is_empty()
            && self.options.cycles.is_none()
            && !self.options.pilot
        {
            let preview = grant.clone();
            let page_count = pages.len();
            let profile = crate::workspace::session::profile(cx);
            Some(cx.spawn(async move |this, cx| {
                let opened =
                    files::run(preview.path.clone(), cx.background_executor(), move || {
                        let root = crate::preview_cache::cache_root(profile.as_deref())?;
                        crate::preview_cache::open_document(
                            &root,
                            &preview,
                            page_count,
                            crate::preview_cache::now_ms(),
                        )
                    })
                    .await;
                let Ok(opened) = opened else {
                    return;
                };
                let _ = this.update(cx, |viewer, cx| {
                    let Some(doc) = viewer.document.as_mut().filter(|doc| doc.id == id) else {
                        return;
                    };
                    doc.preview_cache = Some(Arc::new(opened.cache));
                    doc.preview_cached_pages = opened.pages;
                    doc.preview_cached_jpegs = opened.jpegs;
                    doc.preview_cached_jpeg_bytes = opened.jpeg_bytes;
                    if viewer.rested && viewer.tidy_task.is_none() {
                        viewer
                            .schedule_preview_warm(crate::preview_cache::SIDEBAR_PREWARM_DELAY, cx);
                    }
                });
            }))
        } else {
            None
        };
        self.reset_djvu_banner();
        self.link_tip = Default::default();
        self.margins.opened(&pages, self.reopening());
        self.document = Some(Document {
            grant,
            lease,
            id,
            name,
            path: search_path,
            search: None,
            revision: revision.into(),
            pages,
            pages_generation: 0,
            reader: reader.clone(),
            session,
            tiles: Tiles::default(),
            rotated_stand_ins: std::collections::HashMap::new(),
            dropped_stand_ins: Vec::new(),
            source,
            text: Layer::default(),
            appearance,
            edits,
            changed_pages: Default::default(),
            font_redraws: Default::default(),
            previews: Vec::new(),
            hidden: Vec::new(),
            pictures: Default::default(),
            settling: Default::default(),
            _pump: pump,
            preview_cache,
            preview_cached_pages: std::collections::HashSet::new(),
            preview_cached_jpegs: std::collections::HashMap::new(),
            preview_cached_jpeg_bytes: 0,
            preview_loading_pages: std::collections::HashSet::new(),
            preview_refused_bytes: std::collections::HashMap::new(),
            preview_writing_pages: std::collections::HashSet::new(),
            preview_warm_failed_pages: std::collections::HashSet::new(),
            idle_preview_in_flight: None,
            _preview_init_task: preview_init_task,
            _preview_warm_task: None,
            base_retry_task: None,
            labels: reader
                .catalog
                .as_ref()
                .map(|catalog| catalog.page_labels(reader.page_count()))
                .unwrap_or_default(),
        });
        let present = self
            .document
            .as_ref()
            .is_some_and(|doc| doc.labels.present());
        self.record(json!({"event": "page-labels", "present": present}));
        self.status = Status::Presenting;
        // attach() gives a transferred view, recovery or a matching recent
        // position precedence over the document's own destination.
        self.page = reader
            .catalog
            .as_ref()
            .and_then(|catalog| catalog.opening_page(reader.page_count()))
            .unwrap_or(1);
        self.layout_cache.borrow_mut().clear();
        self.geometry = None;
        self.resize_anchor = None;
        self.clear_page_turn_hold();
        self.rested = false;
        self.last_input = Instant::now();
        self.attach(digests, cx);
        self.observe_attachment();
        crate::assistant::runtime::schedule_retire_documents(cx);
        self.commit_open_if_ready(cx);
        self.sync_rest_watch(cx);
        cx.notify();
    }

    /// Moves replies from the session's reader thread to this view without
    /// blocking the UI thread or waking it while nothing arrives.
    fn pump(
        &self,
        id: u64,
        reader: &Arc<reader::Reader>,
        cx: &mut Context<Self>,
    ) -> Result<(reader::Client, Task<()>), Error> {
        let (session, replies) = reader.subscribe();
        // An inert reader has no engine thread or replies to pump.
        #[cfg(test)]
        if session.process_id() == reader::INERT_PID {
            return Ok((session, Task::ready(())));
        }
        let (sender, mut receiver) = channel::unbounded();
        thread::Builder::new()
            .name("evb-view-pump".into())
            .spawn(move || {
                for reader::Message {
                    kind,
                    mut reply,
                    rejected,
                    text_box,
                    spans,
                } in replies
                {
                    if sender.is_closed() {
                        break;
                    }
                    // GPUI images are BGRA; the engine sends straight RGBA.
                    match &mut reply {
                        Ok(Reply::Tile(tile) | Reply::PartialTile(tile)) => {
                            rgba_to_bgra(&mut tile.pixels)
                        }
                        Ok(Reply::DjvuTile(tile)) => rgba_to_bgra(&mut tile.pixels),
                        _ => {}
                    }
                    // Build the inventory off the UI thread after the worker
                    // admitted the envelope and checked its generation.
                    let mut text = match &mut reply {
                        Ok(Reply::Data { data, .. }) if kind != reader::RequestKind::Measure => {
                            data.take()
                                .and_then(|data| PageData::decode_for_page(data, text_box))
                        }
                        _ => None,
                    };
                    let sent = reader::Message::cells(reply, &spans)
                        .into_iter()
                        .all(|reply| {
                            let message = (kind, rejected.clone(), reply, text.take());
                            sender.unbounded_send(message).is_ok()
                        });
                    if !sent {
                        break;
                    }
                }
            })
            .map_err(|error| Error::new("spawn", error))?;
        let pump = cx.spawn(async move |this, cx| {
            while let Some((kind, rejected, reply, text)) = receiver.next().await {
                if this
                    .update(cx, |viewer, cx| {
                        viewer.reply(id, kind, rejected, reply, text, cx)
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        Ok((session, pump))
    }

    fn reply(
        &mut self,
        id: u64,
        kind: reader::RequestKind,
        rejected: Option<String>,
        reply: Result<Reply, Error>,
        text: Option<PageData>,
        cx: &mut Context<Self>,
    ) {
        let Some(document) = self.document.as_mut().filter(|document| document.id == id) else {
            return;
        };
        if kind == reader::RequestKind::Measure {
            let Ok(Reply::Data { data, .. }) = reply else {
                return self.margins_measured(None, cx);
            };
            let print = data.and_then(|data| serde_json::from_value(data).ok());
            return self.margins_measured(print, cx);
        }
        if let Some(digest) = rejected.as_deref()
            && let Some(edits) = &mut document.edits
            && edits.discard_preview(digest)
        {
            document.refresh_slices(None);
            self.editor.feedback_key("errors.annotation.previewFailed");
        }
        // Intercept replies for low-priority idle preview cache warming (D44)
        // before `Tiles` sees them: zero ledger impact, zero repaint churn.
        match &reply {
            Ok(Reply::Tile(tile))
                if tile.fonts.is_none()
                    && document
                        .idle_preview_in_flight
                        .as_ref()
                        .is_some_and(|(gen_id, _)| *gen_id == tile.generation) =>
            {
                let (_, key) = document.idle_preview_in_flight.take().expect("matched");
                let page = key.page;
                if let Some(cache) = document.preview_cache.clone() {
                    let width = tile.width;
                    let height = tile.height;
                    let pixels = tile.pixels.clone();
                    document.preview_writing_pages.insert(page);
                    let doc_id = document.id;
                    cx.spawn(async move |this, cx| {
                        let written = cx
                            .background_executor()
                            .spawn(
                                async move { cache.write_page_bgra(page, width, height, &pixels) },
                            )
                            .await;
                        let _ = this.update(cx, |viewer, cx| {
                            let Some(doc) = viewer.document.as_mut().filter(|d| d.id == doc_id)
                            else {
                                return;
                            };
                            doc.preview_writing_pages.remove(&page);
                            match written {
                                Ok(jpeg) => {
                                    doc.preview_cached_pages.insert(page);
                                    doc.preview_refused_bytes.remove(&page);
                                    if !doc.preview_cached_jpegs.contains_key(&page)
                                        && doc.preview_cached_jpeg_bytes.saturating_add(jpeg.len())
                                            <= crate::preview_cache::MAX_IN_MEMORY_BYTES
                                    {
                                        doc.preview_cached_jpeg_bytes += jpeg.len();
                                        doc.preview_cached_jpegs.insert(page, jpeg);
                                    }
                                    if viewer.can_schedule_preview_warm(cx) {
                                        viewer.schedule_preview_warm(
                                            crate::preview_cache::PAGE_PACE_DELAY,
                                            cx,
                                        );
                                    }
                                }
                                Err(_) => {
                                    doc.preview_warm_failed_pages.insert(page);
                                }
                            }
                        });
                    })
                    .detach();
                }
                return;
            }
            // The disk cache cannot say that rows or characters are missing.
            Ok(Reply::PartialTile(tile) | Reply::Tile(tile))
                if document
                    .idle_preview_in_flight
                    .as_ref()
                    .is_some_and(|(gen_id, _)| *gen_id == tile.generation) =>
            {
                let (_, key) = document.idle_preview_in_flight.take().expect("matched");
                document.preview_warm_failed_pages.insert(key.page);
                if let Some(fonts) = &tile.fonts {
                    document.redraw_with_fonts(&key, fonts.clone(), cx);
                }
                if self.can_schedule_preview_warm(cx) {
                    self.schedule_preview_warm(crate::preview_cache::PAGE_PACE_DELAY, cx);
                }
                return;
            }
            Ok(Reply::Failed {
                generation: Some(gen_id),
                error,
            }) if kind == reader::RequestKind::Tile
                && document
                    .idle_preview_in_flight
                    .as_ref()
                    .is_some_and(|(idle_gen, _)| idle_gen == gen_id) =>
            {
                let (_, key) = document.idle_preview_in_flight.take().expect("matched");
                if health::permanent_refusal(&error.code) {
                    document.tiles.refuse(key, error.clone());
                    cx.notify();
                }
                if self.can_schedule_preview_warm(cx) {
                    self.schedule_preview_warm(Duration::from_millis(250), cx);
                }
                return;
            }
            _ => {}
        }
        let mut tile_reply = false;
        let mut uploaded_tile: Option<TileKey> = None;
        let partial = matches!(reply, Ok(Reply::PartialTile(_)));
        let result = match reply {
            Ok(Reply::Tile(tile) | Reply::PartialTile(tile))
                if matches!(document.source, Source::Pdf(_)) =>
            {
                tile_reply = true;
                let fonts = tile.fonts;
                document
                    .upload(
                        tile.generation,
                        tile.width,
                        tile.height,
                        tile.pixels,
                        partial,
                        &mut self.ledger,
                    )
                    .map(|key| {
                        if let (Some(key), Some(fonts)) = (&key, fonts) {
                            document.redraw_with_fonts(key, fonts, cx);
                        }
                        uploaded_tile = key;
                    })
            }
            Ok(Reply::DjvuTile(tile)) => {
                tile_reply = true;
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
                            false,
                            &mut self.ledger,
                        )
                    })
                    .map(|key| {
                        uploaded_tile = key;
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
                if let Some(page) = document.text.receive(generation, text) {
                    let status = document.text.status(page).as_str();
                    let bytes = document.text.bytes();
                    if matches!(document.source, Source::Djvu(_)) {
                        // Matches painted from the new text: the next rest reports them.
                        self.rested = false;
                    }
                    self.record(json!({"event":"page-text","document":id,"page":page,"status":status,"bytes":bytes}));
                }
                Ok(())
            }
            Ok(Reply::Failed {
                generation: Some(generation),
                error,
            }) if kind == reader::RequestKind::Tile
                && document
                    .tiles
                    .pending(generation)
                    .is_some_and(|key| document.tiles.is_base(key)) =>
            {
                document
                    .tiles
                    .base_failed(generation, error.code == "cancelled", &mut self.ledger);
                // Optional underlays never refuse the page or delay sharp retries.
                if error.code != "cancelled" {
                    self.record(json!({"event": "base-error", "error": error.to_string()}));
                }
                self.send_requests(cx);
                cx.notify();
                return;
            }
            Ok(Reply::Failed { generation, error }) => {
                let mut replan = false;
                let mut delay = false;
                let mut in_viewport = false;
                if let Some(generation) = generation {
                    match kind {
                        reader::RequestKind::Text => {
                            if error.code == "cancelled" {
                                document.text.cancelled(generation);
                            } else {
                                document.text.receive(generation, None);
                            }
                        }
                        reader::RequestKind::Tile => {
                            in_viewport = document.tiles.pending_in_viewport(generation);
                            let mut is_thumbnail = false;
                            if let Some(key) = document.tiles.pending(generation) {
                                is_thumbnail = document.tiles.is_thumbnail(key);
                                match &mut document.source {
                                    Source::Djvu(view) if error.code != "cancelled" => {
                                        view.refuse(key.page);
                                        replan = true;
                                    }
                                    Source::Pdf(_) if health::permanent_refusal(&error.code) => {
                                        document.tiles.refuse(key.clone(), error.clone());
                                        replan = true;
                                    }
                                    // A withdrawal is not a failure: no retry waits for it.
                                    Source::Pdf(_) if error.code != "cancelled" && in_viewport => {
                                        delay = document.tiles.still_wanted(key)
                                    }
                                    _ => {}
                                }
                            }
                            if replan
                                || error.code == "cancelled"
                                || (error.code == "out-of-budget" && !is_thumbnail)
                            {
                                document.tiles.cancelled(generation, &mut self.ledger);
                            } else {
                                document
                                    .tiles
                                    .delivered(generation, false, &mut self.ledger);
                            }
                        }
                        reader::RequestKind::Measure | reader::RequestKind::Other => {}
                    }
                }
                if error.code != "cancelled" {
                    let memory_limited = error.code == "out-of-budget";
                    if in_viewport && memory_limited && self.restore_zoom_hold(true, Some(cx)) {
                        self.record(json!({"event": "engine-error", "error": error.to_string()}));
                        return;
                    }
                    if in_viewport {
                        // A failing page must not hide behind the previous one.
                        self.clear_page_turn_hold();
                    }
                    cx.notify();
                    self.record(json!({"event": "engine-error", "error": error.to_string()}));
                    if delay {
                        self.note_tile_error(memory_limited, error.to_string());
                        self.sync_rest_watch(cx);
                    }
                }
                if delay {
                    self.delay_retry(cx);
                }
                if replan {
                    cx.notify();
                    return;
                }
                Ok(())
            }
            Ok(Reply::Tile(_) | Reply::PartialTile(_)) => {
                Err(Error::new("protocol", "unexpected PDF tile"))
            }
            Ok(_) => Ok(()),
            Err(error) => Err(error),
        };
        let errored = if let Err(error) = result {
            if error.code == "memory" {
                self.record(json!({"event": "tile-memory-error", "error": error.to_string()}));
                if self.restore_zoom_hold(true, Some(cx)) {
                    return;
                }
                self.clear_page_turn_hold();
                self.note_tile_error(true, error.to_string());
                self.sync_rest_watch(cx);
                self.delay_retry(cx);
            } else {
                self.fault(&error.to_string(), cx);
            }
            true
        } else {
            false
        };
        self.send_requests(cx);
        if errored || !tile_reply || self.should_notify_after_tile(uploaded_tile.as_ref()) {
            cx.notify();
        }
    }

    /// Under D33 / D44 complete reveal, an intermediate tile of an incomplete
    /// row or a first partly-drawn page cannot paint yet, so wake paint only
    /// when the uploaded tile completes a revealable row (or raster).
    fn should_notify_after_tile(&self, uploaded: Option<&TileKey>) -> bool {
        if self.busy() {
            return true;
        }
        let Some(document) = &self.document else {
            return true;
        };
        if document.tiles.in_flight_len() == 0 || document.tiles.needs_plan() {
            return true;
        }
        let Some(key) = uploaded else {
            return false;
        };
        self.rail.wanted().contains(key)
            || self.scan_rail_wants(key)
            || document.tiles.row_can_be_shown_in_plan(key)
    }

    fn fault(&mut self, why: &str, cx: &mut Context<Self>) {
        if self
            .document
            .as_ref()
            .is_some_and(|doc| matches!(doc.source, Source::Djvu(_)))
        {
            // A new process cannot establish that every component still
            // belongs to the same revision. Never mix epochs in one cache.
            crate::app_log::error(&format!("DjVu reader session failed: {why}"));
            self.close(cx);
            self.status = Status::Failed(why.into());
            self.record(json!({"event": "session-failed", "error": why}));
        } else {
            self.restart(why);
            self.delay_retry(cx);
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
        document.idle_preview_in_flight = None;
        // The document reader replaces a failed process before reporting
        // its lost request. Other views keep their queued work.
        let restarted = document.session.process_id() != 0;
        if !restarted {
            self.health.start_refused = Some(self.generation);
            self.editor
                .feedback_key_with_detail("common.pageRenderFailed", why.to_owned());
        }
        let line = json!({"event": "restart", "why": why, "ok": restarted});
        self.record(line);
    }

    /// Closes the document and lets the view's share of it go.
    fn close(&mut self, cx: &mut Context<Self>) {
        self.close_document(false, cx);
    }

    fn close_document(&mut self, discarded: bool, cx: &mut Context<Self>) {
        let closed_key = self.doc_key(cx);
        let closed_shared = self.owner().cloned();
        let closed_viewer = cx.entity_id();
        self.tab.pending_all_jump = None;
        // Document closed: clear per-document annotation/bookmark loading state.
        self.notes_import.forget();
        self.bookmarks_load.forget();
        self.export = Default::default();
        self.reset_editor(cx);
        self.detach(discarded, cx);
        self.close_session(cx);
        if let Some(closed_key) = closed_key {
            let last_view = closed_shared
                .as_ref()
                .is_none_or(|shared| shared.read(cx).views() == 0);
            search_all::AllSearch::on_viewer_closed(closed_key, closed_viewer, last_view, cx);
        }
    }

    /// A reopen after Save keeps the shared document and retires this subscription.
    fn close_session(&mut self, cx: &mut Context<Self>) {
        self.tab.picture_open = None;
        self.health.clear_rest_watch();
        self.clear_page_turn_hold();
        self.capture = Default::default();
        let Some(mut document) = self.document.take() else {
            if matches!(self.status, Status::Opening) {
                self.next_document += 1;
                self.status = Status::Empty;
                cx.notify();
            }
            return;
        };
        drop(document.session);
        self.retired_stand_ins.extend(self.label_pictures.retire());
        self.retired_stand_ins
            .extend(document.rotated_stand_ins.drain().map(|(_, image)| image));
        self.retired_stand_ins
            .append(&mut document.dropped_stand_ins);
        self.retired_stand_ins
            .extend(document.pictures.take().into_images());
        document.tiles.close(&mut self.ledger);
        let Document {
            tiles, name, id, ..
        } = document;
        self.closing.push(tiles);
        self.record(json!({"event": "closed", "document": id, "name": name}));
        self.status = Status::Empty;
        self.layout_cache.borrow_mut().clear();
        self.geometry = None;
        self.viewport = (0.0, 0.0);
        self.resize_anchor = None;
        self.planned.clear();
        self.ahead.clear();
        self.rail_overscan.clear();
        self.clear_quiet();
        self.rail.clear();
        self.drag = None;
        crate::assistant::runtime::schedule_retire_documents(cx);
        cx.notify();
    }

    /// Closes the active session for a `reopen` while returning its `Tiles` so
    /// painted tiles can be adopted as cross-revision stand-ins (V-R07 / D33).
    fn close_session_for_reopen(&mut self) -> Option<Tiles<Arc<RenderImage>>> {
        self.health.clear_rest_watch();
        self.clear_page_turn_hold();
        self.capture = Default::default();
        let document = self.document.take()?;
        let Document {
            session,
            _pump: replies,
            tiles,
            mut rotated_stand_ins,
            mut dropped_stand_ins,
            name,
            id,
            ..
        } = document;
        // Nobody waits for what the old session still answers.
        drop(replies);
        drop(session);
        self.retired_stand_ins.extend(self.label_pictures.retire());
        self.retired_stand_ins
            .extend(rotated_stand_ins.drain().map(|(_, image)| image));
        self.retired_stand_ins.append(&mut dropped_stand_ins);
        self.record(json!({"event": "closed", "document": id, "name": name, "reopen": true}));
        self.status = Status::Empty;
        self.layout_cache.borrow_mut().clear();
        self.geometry = None;
        self.resize_anchor = None;
        self.planned.clear();
        self.ahead.clear();
        self.rail_overscan.clear();
        self.clear_quiet();
        self.rail.clear();
        self.drag = None;
        Some(tiles)
    }

    /// Releases a background tab's engine session and all tiles immediately
    /// without waiting for a paint frame (W22 cold eviction).
    fn close_session_cold(&mut self, cx: &mut Context<Self>) {
        self.health.clear_rest_watch();
        self.clear_page_turn_hold();
        self.capture = Default::default();
        let Some(mut document) = self.document.take() else {
            return;
        };
        drop(document.session);
        self.multiplied.clear();
        self.label_pictures.clear();
        document.rotated_stand_ins.clear();
        document.dropped_stand_ins.clear();
        document.tiles.lost_in_flight(&mut self.ledger);
        let images = document.tiles.release_hidden(&mut self.ledger);
        drop(images);
        self.ledger.set_hidden(true);
        crate::tiles::trim_allocator(cx);
        self.status = Status::Empty;
        self.layout_cache.borrow_mut().clear();
        self.geometry = None;
        self.viewport = (0.0, 0.0);
        self.resize_anchor = None;
        self.planned.clear();
        self.ahead.clear();
        self.rail_overscan.clear();
        self.clear_quiet();
        self.rail.clear();
        self.drag = None;
        self.rested = false;
        cx.notify();
    }

    fn pages(&self) -> &[PageBox] {
        self.document
            .as_ref()
            .map_or(&[], |document| &document.pages)
    }

    /// The pages at the size they have on screen.
    fn layout_pages(&self) -> &[PageBox] {
        self.margins.boxes().unwrap_or_else(|| self.pages())
    }

    fn viewport_pages(&self) -> &[u32] {
        self.document
            .as_ref()
            .map_or(&[], |document| document.reader.viewport_pages())
    }

    fn layout_identity(&self) -> (u64, u64) {
        let hidden = u64::from(self.margins.boxes().is_some()) << 63;
        self.document
            .as_ref()
            .map_or((0, 0), |doc| (doc.id, doc.pages_generation | hidden))
    }

    /// The scale a layout of the given viewport uses now (O(1) cached, V-R12 / L06).
    fn scale(&self, viewport: (f64, f64)) -> f64 {
        self.scale_for_target(self.page, viewport)
    }

    fn scale_for_target(&self, page: usize, viewport: (f64, f64)) -> f64 {
        let pages = self.layout_pages();
        let (doc_id, pages_gen) = self.layout_identity();
        match self.zoom {
            Zoom::Manual(scale) => scale,
            Zoom::FitWidth => self.layout_cache.borrow_mut().fit_width_scale(
                doc_id,
                pages_gen,
                pages,
                self.rotation,
                self.equalize_widths,
                page,
                viewport.0,
                self.continuous,
                self.view_mode,
            ),
            Zoom::FitHeight => self.layout_cache.borrow_mut().fit_height_scale(
                doc_id,
                pages_gen,
                pages,
                self.rotation,
                self.equalize_widths,
                page,
                viewport.1,
                self.view_mode,
            ),
        }
    }

    /// The first and last page of the row showing the current page.
    fn row(&self) -> (usize, usize) {
        self.view_mode.row_bounds(self.page, self.pages().len())
    }

    /// D48: view-only per-page downscaling of same-shape `> 2x` width outliers
    /// applies in continuous layout at every zoom except Fit Height and explicit
    /// `equalizePageWidths`.
    fn normalize_same_shape_outliers(&self) -> bool {
        self.continuous && !self.equalize_widths && self.zoom != Zoom::FitHeight
    }

    /// Available row height for per-row continuous Fit Height (Stable `c83d153aeb`,
    /// `2267dd90d3`: active in continuous Fit Height regardless of `equalize_widths`).
    fn per_row_fit_height(&self, viewport: (f64, f64)) -> Option<f64> {
        if self.continuous && self.zoom == Zoom::FitHeight {
            let available = viewport.1 - layout::GUTTER * 2.0;
            (available.is_finite() && available > 0.0).then_some(available)
        } else {
            None
        }
    }

    /// The layout of the current state: every page in continuous mode, the
    /// current row alone (one page, or a facing pair) in paged mode.
    /// Reuses a cached `Arc<Geometry>` whenever inputs are unchanged (V-R12).
    fn layout(&self, viewport: (f64, f64), scale_factor: f32) -> Arc<Geometry> {
        let pages = self.layout_pages();
        let (doc_id, pages_gen) = self.layout_identity();
        let target_row_height = self.per_row_fit_height(viewport);
        let scale = if target_row_height.is_some() {
            1.0
        } else {
            self.scale(viewport)
        };
        self.layout_cache.borrow_mut().geometry(
            doc_id,
            pages_gen,
            pages,
            self.rotation,
            self.equalize_widths,
            self.view_mode,
            self.right_to_left(),
            self.continuous,
            self.page,
            scale,
            target_row_height,
            viewport,
            scale_factor,
            0.0,
        )
    }

    fn set_equalize_widths(&mut self, equalize: bool) {
        if equalize == self.equalize_widths {
            return;
        }
        if self.geometry.is_some() {
            self.relayout_around(self.centre(), false, |viewer| {
                viewer.equalize_widths = equalize;
            });
        } else {
            self.equalize_widths = equalize;
        }
    }

    /// The page number of a geometry's page index.
    fn page_of(&self, index: usize) -> usize {
        if self.continuous {
            index + 1
        } else {
            self.row().0 + index
        }
    }

    fn geometry_page(&self, page: usize) -> usize {
        if self.continuous {
            page
        } else {
            let (first, last) = self.row();
            page.clamp(first, last.max(first)) - first + 1
        }
    }

    fn held_before(&self, focus: (f64, f64)) -> Option<HeldBefore> {
        self.geometry.clone().map(|geometry| HeldBefore {
            zoom: self.zoom,
            scroll: self.scroll,
            geometry,
            scale_factor: self.scale_factor,
            focus,
            page: self.page,
        })
    }

    /// Changes state with `change`, then restores `anchor` taken from the
    /// geometry before it, holding the page edges it filled.
    fn relayout_around(
        &mut self,
        focus: (f64, f64),
        reversible: bool,
        change: impl FnOnce(&mut Self),
    ) {
        let (before, held_before) = (self.geometry.clone(), self.held_before(focus));
        let (page_before_val, row_before) = (self.page, self.row());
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
        let place = (anchor_and_hold.zip(page_before)).map(|((anchor, hold), page)| {
            (self.turn_anchor(Anchor { page, ..anchor }, true), hold)
        });
        change(self);
        let geometry = self.layout(self.viewport, self.scale_factor);
        self.scroll = match place {
            Some((anchor, hold))
                if self.continuous || (self.row().0..=self.row().1).contains(&anchor.page) =>
            {
                geometry.scroll_for_anchor(
                    &Anchor {
                        page: self.geometry_page(anchor.page),
                        ..self.turn_anchor(anchor, false)
                    },
                    hold,
                )
            }
            _ => {
                geometry.scroll_for_anchor(&Anchor::page_start(self.geometry_page(self.page)), None)
            }
        };
        self.last_scroll = self.scroll;
        let turned = if self.continuous {
            self.indicated_page(&geometry, geometry.settled(self.scroll)) != page_before_val
        } else {
            self.page != page_before_val
                || (self.zoom_hold_before().is_some() && self.row() != row_before)
        };
        (self.geometry, self.resize_anchor) = (Some(geometry), None);
        if !reversible || turned {
            self.hold_picture(HoldKind::Turn(false));
        } else {
            self.hold_zoom_or_wait(held_before);
        }
        self.rested = false;
    }

    fn zoom_settling(&self) -> bool {
        self.gesture.as_ref().is_some_and(|g| g.settles.is_some())
    }

    fn zoom_hold_before(&self) -> Option<&HeldBefore> {
        self.page_turn_hold
            .as_ref()
            .and_then(PageTurnHold::zoom_before)
    }

    fn same_surface(&self, b: &HeldBefore) -> bool {
        self.viewport == (b.geometry.viewport_width, b.geometry.viewport_height)
            && self.scale_factor == b.scale_factor
    }

    fn hold_zoom_or_wait(&mut self, before: Option<HeldBefore>) {
        match before {
            Some(b) => self.hold_picture(HoldKind::Zoom(b)),
            None => self.zoom_waiting_sharp = true,
        }
    }

    /// Every jump to another place keeps the picture until the place is complete.
    fn hold_for_jump(&mut self, page: usize) {
        self.hold_picture(HoldKind::Turn(page == self.page));
    }

    /// Keeps the complete picture on screen until the new view is complete.
    /// A turn never promotes to zoom; a page/row turn during a zoom demotes it to a bounded turn hold.
    fn hold_picture(&mut self, kind: HoldKind) {
        let is_zoom = matches!(kind, HoldKind::Zoom(_));
        if let Some(hold) = self.page_turn_hold.as_mut() {
            hold.pressed = false;
            let (was_zoom, mut need_marks) = (hold.zoom_before().is_some(), None);
            match (&mut hold.kind, kind) {
                (HoldKind::Zoom(existing), HoldKind::Zoom(next)) => existing.focus = next.focus,
                (HoldKind::Turn(_), HoldKind::Zoom(_)) => self.zoom_waiting_sharp = true,
                (_, HoldKind::Turn(same_page)) if was_zoom || !same_page => {
                    if was_zoom {
                        hold.deadline = None;
                    }
                    hold.kind = HoldKind::Turn(same_page);
                    (self.gesture, self.zoom_waiting_sharp) = (None, false);
                    need_marks =
                        (!same_page && hold.marks.is_empty()).then(|| hold.frame.places.clone());
                }
                _ => {}
            }
            if let Some(places) = need_marks
                && let Some(doc) = self.document.as_ref()
            {
                self.page_turn_hold.as_mut().expect("held").marks = self.marks_on(doc, &places);
            }
            return;
        }
        if !is_zoom && self.quiet.on {
            self.zoom_waiting_sharp = false;
            return;
        }
        let Some(doc) = self.document.as_ref() else {
            return;
        };
        let Some(frame) = self
            .last_complete_frame
            .clone()
            .filter(|f| f.document_id == Some(doc.id) && doc.tiles.has_live_leases(&f.keys))
        else {
            self.last_complete_frame = None;
            self.zoom_waiting_sharp = is_zoom;
            return;
        };
        let marks = matches!(kind, HoldKind::Turn(false))
            .then(|| self.marks_on(doc, &frame.places))
            .unwrap_or_default();
        if let Some(doc) = self.document.as_mut() {
            doc.tiles.set_held(frame.keys.clone(), &mut self.ledger);
        }
        self.zoom_waiting_sharp &= is_zoom;
        self.page_turn_hold = Some(PageTurnHold {
            kind,
            marks,
            frame,
            pressed: false,
            deadline: None,
        });
    }

    /// The search matches on `places`, for a picture that outlives its pages' text.
    fn marks_on(
        &self,
        document: &Document,
        places: &[Placement],
    ) -> Vec<(Placement, Vec<[f64; 8]>, bool)> {
        let on = |page: usize| places.iter().find(|place| place.number == page).copied();
        self.search_marks()
            .iter()
            .filter_map(|mark| {
                let place = on(mark.page)?;
                Some((place, document.text.mark_quads(mark)?, mark.current))
            })
            .collect()
    }

    /// The button went up, or its release was lost.
    fn release_held_picture(&mut self, cx: &mut Context<Self>) {
        if let Some(hold) = self.page_turn_hold.as_mut()
            && std::mem::take(&mut hold.pressed)
        {
            if self.last_complete_frame.is_none() {
                self.clear_page_turn_hold();
            }
            cx.notify();
        }
    }

    fn drop_held_frame(&mut self) {
        self.last_complete_frame = None;
        self.end_page_turn_hold(true);
        self.retire_stretched();
    }

    fn clear_page_turn_hold(&mut self) {
        (self.gesture, self.zoom_waiting_sharp) = (None, false);
        self.drop_held_frame();
    }

    fn retire_stretched(&mut self) {
        let mut left = std::mem::take(&mut self.rail.stretched.left);
        left.append(&mut self.scan.rail.stretched.left);
        self.retire_unowned(left);
    }

    /// Whether a picture that left the tiles is still painted: it stays in the atlas then.
    fn holds_picture(&self, image: &Arc<RenderImage>) -> bool {
        let in_hold = |h: &PageTurnHold| h.frame.images.iter().any(|(_, i)| Arc::ptr_eq(i, image));
        self.page_turn_hold.as_ref().is_some_and(in_hold)
            || self.rail.stretched.holds(image)
            || self.scan.rail.stretched.holds(image)
    }

    fn end_page_turn_hold(&mut self, cancelled: bool) {
        let Some(hold) = self.page_turn_hold.take() else {
            return;
        };
        self.margins.zoom_before = None;
        let retire_unwanted = hold
            .zoom_before()
            .is_some_and(|before| cancelled || before.scale_factor != self.scale_factor);
        if let Some(doc) = self.document.as_mut() {
            doc.tiles.clear_held(retire_unwanted, &mut self.ledger);
        }
        // An image only the hold still owns was evicted meanwhile and painted
        // back into the window's atlas: it has to leave it again.
        self.retire_unowned(hold.frame.images);
    }

    fn retire_unowned(&mut self, images: StretchedImages) {
        self.retired_stand_ins.extend(
            images
                .into_iter()
                .map(|(_, image)| image)
                .filter(|image| Arc::strong_count(image) == 1),
        );
    }

    fn start_page_turn_deadline(&mut self, cx: &mut Context<Self>) {
        let Some(hold) = self.page_turn_hold.as_mut() else {
            return;
        };
        if hold.zoom_before().is_some() {
            return;
        }
        hold.deadline.get_or_insert_with(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(PAGE_TURN_HOLD_LIMIT).await;
                let _ = this.update(cx, |viewer, cx| {
                    if let Some(hold) = viewer.page_turn_hold.as_mut()
                        && (hold.zoom_before().is_some() || hold.pressed)
                    {
                        // The next paint starts it again if needed.
                        hold.deadline = None;
                        return;
                    }
                    viewer.drop_held_frame();
                    cx.notify();
                });
            })
        });
    }

    fn zoom_to(&mut self, zoom: Zoom, focus: (f64, f64)) {
        self.gesture = None;
        self.apply_zoom(zoom, focus);
        self.withdraw_outdated_zoom_work(None);
    }

    fn apply_zoom(&mut self, zoom: Zoom, focus: (f64, f64)) {
        self.wheel.glide.settle(&mut self.scroll);
        self.margins.zoom_before = None;
        self.editor.note_tooltip.dismiss_on_viewport_change();
        if matches!(
            self.editor.feedback_state().map(|n| n.key()),
            Some("zoom.memoryLimited" | "errors.file.renderFailedDescription")
        ) {
            self.editor.feedback_key("");
        }
        match (zoom, self.geometry.clone()) {
            (Zoom::Manual(_), Some(current)) => {
                let before = self.held_before(focus);
                self.hold_zoom_or_wait(before);
                let (g0, s0) = self
                    .zoom_hold_before()
                    .filter(|b| self.gesture.is_none() && self.same_surface(b))
                    .map_or((current, self.scroll), |b| (b.geometry.clone(), b.scroll));
                self.zoom = zoom;
                let geometry = self.layout(self.viewport, self.scale_factor);
                self.scroll = g0.zoomed(s0, &geometry, focus);
                (self.geometry, self.resize_anchor, self.rested) = (Some(geometry), None, false);
            }
            (Zoom::FitHeight, _) if self.continuous => {
                let before = self.held_before(focus);
                self.zoom = zoom;
                self.clear_quiet();
                self.wheel.fence(&mut self.scroll);
                let count = self.pages().len();
                if count > 0 {
                    let page = self.page.clamp(1, count);
                    self.hold_zoom_or_wait(before);
                    self.land(page, |v| v.restore_anchor(&Anchor::page_start(page)));
                }
            }
            _ => self.relayout_around(focus, true, |viewer| viewer.zoom = zoom),
        }
        self.read_forward();
    }

    fn read_forward(&mut self) {
        if self.ledger.policy().read_ahead_views() > 1 {
            self.scroll_dir.1 = i8::from(self.jump_landing.is_some());
        }
    }

    fn withdraw_outdated_zoom_work(&mut self, geometry: Option<&Arc<Geometry>>) {
        let Some(g) = geometry.or(self.geometry.as_ref()) else {
            return;
        };
        let keys = self.current_visible_keys(g);
        if let Some(d) = self
            .document
            .as_mut()
            .filter(|d| d.tiles.has_in_flight_outside(&keys))
        {
            d.session.plan(&keys, None);
        }
    }

    /// Tile only the paper we show. The engine still needs each tile in full-sheet coordinates.
    fn page_keys(
        &self,
        page: &Placed,
        [x0, y0, x1, y1]: [i64; 4],
        leading: Option<i8>,
    ) -> impl Iterator<Item = TileKey> {
        let [l, t, r, b] = page.paper();
        let (width, height) = ((r - l) as u32, (b - t) as u32);
        let visible = [x0 - l, y0 - t, x1 - l, y1 - t];
        let size = self.options.tile;
        let grid = match leading {
            Some(dir) => tiles::leading_edge_grid(width, height, visible, size, dir),
            None => tiles::grid(width, height, visible, size),
        };
        grid.into_iter()
            .filter_map(move |[x, y, w, h]| self.key(page, [x + l as u32, y + t as u32, w, h]))
    }

    fn visible_keys(&self, placed: &[Placed], first: bool) -> Vec<TileKey> {
        let mut keys = Vec::new();
        for &want in &[true, false] {
            if !first && want {
                continue;
            }
            for p in placed
                .iter()
                .filter(|p| !first || (p.page == self.page) == want)
            {
                let visible = p.viewport_rect(self.viewport, f64::from(self.scale_factor));
                keys.extend(self.page_keys(p, visible, None));
            }
        }
        keys
    }

    fn current_visible_keys(&self, geometry: &Geometry) -> Vec<TileKey> {
        self.visible_keys(&self.place(geometry, self.scale_factor), false)
    }

    /// Restores the shown zoom for Escape cancel, scroll cancel, or memory-limit rollback.
    fn restore_zoom_hold(&mut self, memory_limited: bool, cx: Option<&mut Context<Self>>) -> bool {
        let Some(before) = self.zoom_hold_before().cloned() else {
            return false;
        };
        let hold = self.page_turn_hold.take().expect("checked");
        (self.gesture, self.zoom_waiting_sharp) = (None, false);
        self.set_current_page(before.page);
        let (scroll, geom) = if self.same_surface(&before) {
            self.zoom = before.zoom;
            (before.scroll, before.geometry)
        } else if memory_limited {
            self.zoom = Zoom::Manual(f64::from(hold.frame.zoom));
            let g = self.layout(self.viewport, self.scale_factor);
            (g.settled(before.scroll), g)
        } else {
            self.zoom = before.zoom;
            let g = self.layout(self.viewport, self.scale_factor);
            (before.geometry.zoomed(before.scroll, &g, before.focus), g)
        };
        self.scroll = scroll;
        let keep = self.current_visible_keys(&geom);
        (self.geometry, self.resize_anchor, self.rested) = (Some(geom), None, false);
        if let Some(doc) = self
            .document
            .as_mut()
            .filter(|d| Some(d.id) == hold.frame.document_id)
        {
            let rail = self.rail.wanted().to_vec();
            doc.session.plan(&keep, None);
            doc.tiles
                .plan_with_rail(keep, rail, vec![], vec![], &mut self.ledger);
            doc.tiles.clear_held(true, &mut self.ledger);
        }
        self.retire_unowned(hold.frame.images);
        if memory_limited {
            self.editor.feedback_key("zoom.memoryLimited");
            if let Some(cx) = cx {
                // Planning can roll back during prepaint, after the toolbar read
                // the target. GPUI ignores invalidations until drawing finishes.
                let viewer = cx.entity_id();
                cx.defer(move |cx| cx.notify(viewer));
            }
        }
        true
    }

    fn centre(&self) -> (f64, f64) {
        (self.viewport.0 / 2.0, self.viewport.1 / 2.0)
    }

    fn jump(&mut self, page: usize) {
        self.clear_quiet();
        self.wheel.fence(&mut self.scroll);
        self.scroll_dir.1 = if page == self.pages().len() { -1 } else { 0 };
        self.position_page(page);
    }

    /// Shared placement for commands, layout and paged wheel turns. Only
    /// commands take ownership away from the current gesture.
    fn position_page(&mut self, page: usize) {
        let count = self.pages().len();
        if count == 0 {
            return;
        }
        self.position_anchor(Anchor::page_start(page.clamp(1, count)).into(), None);
    }

    fn set_current_page(&mut self, page: usize) {
        if self.page != page {
            self.clear_active_bookmark();
            self.jump_landing = None;
            self.page = page;
        }
    }

    fn position_anchor(&mut self, target: NavigationTarget, across: Option<[f64; 2]>) {
        let anchor = target.anchor;
        self.hold_for_jump(target.page);
        self.land(target.page, |viewer| {
            let before = viewer.scroll;
            viewer.restore_anchor(&anchor);
            if target.keep[0] {
                viewer.scroll.left = before.left;
                viewer.scroll.slack.x = before.slack.x;
            }
            if target.keep[1] {
                viewer.scroll.top = before.top;
                viewer.scroll.slack.y = before.slack.y;
            }
            if let Some(span) = across {
                let geometry = viewer.geometry.as_ref().unwrap();
                let number = viewer.geometry_page(anchor.page);
                let sheet = viewer.sheet_rect(anchor.page, geometry.page_rects[number - 1]);
                viewer.scroll = geometry.reveal_across(
                    viewer.scroll,
                    number,
                    span.map(|x| sheet.left + sheet.width * x),
                );
            }
        });
    }

    fn land(&mut self, page: usize, place: impl FnOnce(&mut Self)) {
        let previous = self.page;
        self.set_current_page(page);
        place(self);
        self.last_scroll = self.scroll;
        self.jump_landing = self.continuous.then_some(self.page);
        self.resize_anchor = None;
        self.rested = false;
        if self.page != previous {
            self.publish_turn(previous);
        }
    }

    /// Publishes a page change to the reader immediately at click time so
    /// abandoned decodes cancel without waiting for the next paint frame, and
    /// stale replies cannot dispatch more tiles for the old row.
    fn publish_turn(&mut self, previous: usize) {
        let Some(document) = self.document.as_mut() else {
            return;
        };
        let total = document.pages.len();
        if total == 0 {
            return;
        }
        let next = if self.continuous {
            // A continuous landing can still show part of the previous row.
            let (Source::Pdf(_), Some(geometry)) = (&document.source, &self.geometry) else {
                return;
            };
            let Some(range) = geometry.visibility(geometry.settled(self.scroll), 0.).range else {
                return;
            };
            range
        } else {
            let row = self.view_mode.row_bounds(self.page, total);
            if self.view_mode.row_bounds(previous, total) == row {
                return;
            }
            row
        };
        // Drop the rows we passed. Only the next layout knows which
        // rectangles beyond the landing still belong to the new plan.
        let keep_pages = if self.page > previous {
            next.0 as u32..=total as u32
        } else {
            1..=next.1 as u32
        };
        let keep = document
            .tiles
            .invalidate_for_turn(keep_pages, &mut self.ledger);
        document.session.plan(&keep, None);
    }

    // The minimum scale can leave even a fitted strip taller than the window.
    fn fits_height(&self, page: usize) -> bool {
        self.continuous
            && self.zoom == Zoom::FitHeight
            && self
                .layout(self.viewport, self.scale_factor)
                .page_rects
                .get(page - 1)
                .is_some_and(|r| r.height <= self.viewport.1)
    }

    fn explicit_anchor(
        &mut self,
        anchor: impl Into<NavigationTarget>,
        across: Option<[f64; 2]>,
        cx: &gpui::App,
    ) {
        self.clear_quiet();
        self.wheel.fence(&mut self.scroll);
        if let Some(key) = self.history_key(cx) {
            let live = self.history_anchor();
            self.tab
                .history
                .explicit_jump(key, live, self.navigation_rows());
        }
        self.position_anchor(anchor.into(), across);
        self.read_forward();
    }

    fn destination_anchor(&self, page: usize, fraction: f64, offset: f64) -> Anchor {
        let mut anchor = Anchor::page_start(page);
        if !self.fits_height(page) {
            anchor.page_y_fraction = fraction.clamp(0., 1.);
            anchor.viewport_y_fraction = offset;
            anchor.affinity = layout::Affinity::Center;
        }
        anchor
    }

    #[cfg(test)]
    fn jump_to_page_fraction(&mut self, page: usize, fraction: f64, cx: &gpui::App) {
        if self.pages().is_empty() {
            return;
        }
        let target = page.clamp(1, self.pages().len());
        self.explicit_anchor(self.destination_anchor(target, fraction, 0.), None, cx);
    }

    fn reveal_hit(
        &mut self,
        page: usize,
        (fraction, [x0, top, x1, bottom]): (f64, [f64; 4]),
    ) -> bool {
        let (left, y) = (f64::from(self.origin.0), f64::from(self.origin.1));
        let number = self.geometry_page(page);
        let geometry = self.layout(self.viewport, self.scale_factor);
        let mut scroll = self.scroll;
        if top < y || bottom > y + self.viewport.1 {
            let mut local = self.destination_anchor(page, fraction, 0.4);
            local.page = number;
            scroll.top = geometry.scroll_for_anchor(&local, None).top;
            scroll.slack.y = 0.;
        }
        let across = [x0, x1].map(|x| x - left + self.scroll.left);
        scroll = geometry.reveal_across(scroll, number, across);
        let moved = self.scroll != scroll;
        if moved {
            self.clear_quiet();
            self.hold_for_jump(page);
        }
        if moved || page != self.page {
            self.land(page, |viewer| viewer.scroll = scroll);
        }
        moved
    }

    fn rotate(&mut self, quarter_turns: u16) {
        let centre = self.centre();
        self.relayout_around(centre, false, |viewer| {
            viewer.rotation = (viewer.rotation + quarter_turns * 90) % 360
        });
    }

    /// A02: the page under the viewport centre stays there, so the anchor
    /// and the current-page indicator survive the toggle.
    fn set_continuous(&mut self, continuous: bool) {
        if continuous == self.continuous {
            return;
        }
        let centre = self.centre();
        self.relayout_around(centre, false, |viewer| viewer.continuous = continuous);
    }

    /// A28: single, facing, or facing with a lone first page.
    fn set_view_mode(&mut self, view_mode: layout::ViewMode) {
        if view_mode == self.view_mode {
            return;
        }
        let centre = self.centre();
        self.relayout_around(centre, false, |viewer| viewer.view_mode = view_mode);
    }

    fn right_to_left(&self) -> bool {
        self.right_to_left.unwrap_or_else(|| {
            self.document
                .as_ref()
                .and_then(|doc| doc.reader.catalog.as_ref())
                .is_some_and(|catalog| catalog.right_to_left)
        })
    }

    fn set_right_to_left(&mut self, rtl: bool) {
        self.relayout_around(self.centre(), false, |viewer| {
            viewer.right_to_left = Some(rtl)
        });
    }

    /// The next or previous row's first page.
    fn turn(&mut self, forward: bool) {
        self.wheel.fence(&mut self.scroll);
        self.step_row(forward);
    }

    fn step_row(&mut self, forward: bool) {
        self.scroll_dir.1 = if forward { 1 } else { -1 };
        let (previous, next) = self.view_mode.turn_targets(self.page, self.pages().len());
        if let Some(page) = if forward { next } else { previous } {
            self.entry.clear();
            self.position_page(page);
        }
    }

    /// A turn made by scrolling arrives at the near edge of the next row.
    fn step_to_edge(&mut self, forward: bool) {
        self.step_row(forward);
        if !forward {
            let geometry = self.layout(self.viewport, self.scale_factor);
            self.scroll.top = (geometry.content_height - geometry.viewport_height).max(0.0);
            self.last_scroll = self.scroll;
        }
    }

    /// The height of the row shown in single-page mode, at its own zoom.
    fn row_height(&self) -> f64 {
        let geometry = self.layout(self.viewport, self.scale_factor);
        geometry
            .rows
            .first()
            .map_or(1.0, |row| row.rect.height.max(1.0))
    }

    /// An area drawn on the picture a zoom still shows, in the view behind it.
    fn behind_held_picture(
        &self,
        geometry: &Geometry,
        start: gpui::Point<Pixels>,
        end: gpui::Point<Pixels>,
    ) -> Option<((f64, f64), (f64, f64))> {
        let hold = self
            .page_turn_hold
            .as_ref()
            .filter(|hold| self.gesture.is_none() && hold.interactive())?;
        let centre = start + (end - start) / 2.;
        let shown = hold
            .frame
            .places
            .iter()
            .find(|place| place.bounds.contains(&centre))?;
        let rect = geometry
            .page_rects
            .get(self.geometry_page(shown.number).checked_sub(1)?)?;
        let map = |p: gpui::Point<Pixels>| {
            let from = p - shown.bounds.origin;
            (
                rect.left - self.scroll.left
                    + f64::from(from.x / shown.bounds.size.width) * rect.width,
                rect.top - self.scroll.top
                    + f64::from(from.y / shown.bounds.size.height) * rect.height,
            )
        };
        Some((map(start), map(end)))
    }

    /// #2510: the dragged area, in window pixels, fills the viewport with
    /// its centre at the viewport centre, scaled from the current zoom.
    fn zoom_to_area(&mut self, start: gpui::Point<Pixels>, end: gpui::Point<Pixels>) -> bool {
        let Some(geometry) = self.geometry.clone() else {
            return false;
        };
        let point = |p: gpui::Point<Pixels>| {
            (
                f64::from(f32::from(p.x) - self.origin.0),
                f64::from(f32::from(p.y) - self.origin.1),
            )
        };
        let (a, b) = (point(start), point(end));
        let (width, height) = ((a.0 - b.0).abs(), (a.1 - b.1).abs());
        if width < AREA_MIN || height < AREA_MIN {
            return false;
        }
        let (viewport_width, viewport_height) = self.viewport;
        let (a, b) = self
            .behind_held_picture(&geometry, start, end)
            .unwrap_or((a, b));
        let (width, height) = ((a.0 - b.0).abs(), (a.1 - b.1).abs());
        let centre = ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
        let anchor = geometry.anchor_from_scroll(
            self.scroll,
            (
                centre.0 / viewport_width.max(1.0),
                centre.1 / viewport_height.max(1.0),
            ),
        );
        let base_scale = geometry.scale_for_page(anchor.page, self.scale(self.viewport));
        let next = layout::clamp_manual_zoom(
            base_scale * (viewport_width / width).min(viewport_height / height),
        );
        let page = self.page_of(anchor.page.max(1) - 1);
        let before = self.held_before(centre);
        self.zoom = Zoom::Manual(next);
        let geometry = self.layout(self.viewport, self.scale_factor);
        self.scroll = geometry.scroll_for_anchor(
            &Anchor {
                page: self.geometry_page(page),
                viewport_x_fraction: 0.5,
                viewport_y_fraction: 0.5,
                ..anchor
            },
            None,
        );
        self.geometry = Some(geometry);
        self.resize_anchor = None;
        self.hold_zoom_or_wait(before);
        self.rested = false;
        true
    }

    fn scroll_by(&mut self, dx: f64, dy: f64) {
        self.last_input = Instant::now();
        self.wheel.fence(&mut self.scroll);
        self.editor.note_tooltip.dismiss_on_viewport_change();
        self.cancel_reveal();
        self.scroll_delta(dx, dy, None);
    }

    /// Space reads on by one screen, as in Stable, and keeps the last lines in
    /// sight. A page shown whole gives way to the next one.
    fn scroll_screen(&mut self, forward: bool) {
        let height = self.viewport.1;
        let page = self.geometry_page(self.page);
        let whole = self.geometry.as_ref().is_some_and(|geometry| {
            let row = geometry.row_for_page(page);
            row.is_some_and(|row| {
                let top = row.rect.top - geometry.physical_scroll_origin - self.scroll.top;
                let shown = if forward {
                    top + row.rect.height <= height + 0.5
                } else {
                    top >= -0.5
                } && row.rect.height <= height + 1.0;
                // Rows several to a screen go by the screen too.
                shown && (!self.continuous || row.rect.height * 2.0 > height)
            })
        });
        if whole {
            self.wheel.fence(&mut self.scroll);
            if self.continuous {
                self.step_row(forward);
            } else {
                self.step_to_edge(forward);
            }
            return;
        }
        // Chromium's step for the same key.
        let screen = (height * 0.875).max(height - 40.0);
        self.scroll_by(0.0, if forward { screen } else { -screen });
        self.quiet.scrolled = false;
    }

    fn cancel_pending_zoom_for_scroll(&mut self) {
        if let Some(gesture) = &mut self.gesture {
            // Request the new position immediately, retaining the pinch
            // picture until this scale has its first sharp view.
            gesture.settles = None;
        } else if self.zoom_hold_before().is_some()
            && !self
                .geometry
                .as_ref()
                .zip(self.document.as_ref())
                .is_some_and(|(g, d)| d.tiles.all_ready(&self.current_visible_keys(g)))
        {
            self.restore_zoom_hold(false, None);
        }
    }

    fn scroll_delta(&mut self, dx: f64, dy: f64, wheel: Option<(Instant, Option<f64>)>) {
        if self.geometry.is_none() {
            return;
        }
        if dx != 0.0 || dy != 0.0 {
            self.cancel_pending_zoom_for_scroll();
            self.resize_anchor = None;
            self.editor.note_tooltip.dismiss_on_viewport_change();
        }
        let Some(geometry) = &self.geometry else {
            return;
        };
        let max_top = (geometry.content_height - geometry.viewport_height).max(0.0);
        if !self.continuous {
            let (first, last) = self.row();
            let forward = dy > 0.0 && self.scroll.top >= max_top && last < self.pages().len();
            let backward = dy < 0.0 && self.scroll.top <= 0.0 && first > 1;
            // Stable never turns on a mostly horizontal wheel packet: it is
            // wobble in a gesture that already turned, or an ordinary pan.
            let sideways = wheel.is_some() && (dy == 0.0 || dy.abs() < dx.abs());
            if sideways && self.wheel.turned() {
                return;
            }
            if wheel.is_some() && !sideways {
                self.wheel.travel(dy);
            }
            if !sideways && (forward || backward) {
                if let Some((_, Some(notches))) = wheel {
                    self.wheel.notch(notches);
                }
                self.quiet.scrolled |= wheel.is_some() || self.drag.is_some();
                // More travel than one row steps several at once.
                loop {
                    let Some((_, notches)) = wheel else {
                        self.step_to_edge(forward);
                        break;
                    };
                    let height = self.row_height();
                    if !self.wheel.turn(height, notches.is_some()) {
                        break;
                    }
                    let page = self.page;
                    self.step_to_edge(forward);
                    if self.page == page {
                        break;
                    }
                }
                return;
            }
            if !sideways && dy != 0.0 {
                self.wheel.interior();
            }
        }
        let before = self.scroll;
        self.scroll = geometry.scrolled(self.scroll, dx, dy);
        if self.scroll.left != before.left || self.scroll.top != before.top {
            self.jump_landing = None;
            self.quiet.scrolled = true;
        }
        // Publish the thumb's landing before notifying the toolbar. The toolbar, the slow
        // bubble and the fast strip read this same page until the next move.
        if self.continuous && self.thumb_owns_page() && self.scroll != before {
            let page = geometry.page_indicator(self.scroll, self.page);
            self.set_current_page(page);
        }
        self.rested = false;
        if self.scroll != before && self.gesture.is_none() {
            // The reader moved on: a held picture would look frozen.
            self.clear_page_turn_hold();
        }
        if let Some(doc) = self.document.as_mut() {
            doc._preview_warm_task = None;
        }
    }

    fn on_wheel(&mut self, event: &ScrollEvent, window: Option<&Window>, cx: &mut Context<Self>) {
        let delta = wheel::pixel_delta(event.delta);
        let (dx, dy) = (f64::from(f32::from(delta.x)), f64::from(f32::from(delta.y)));
        let intent = wheel::intent(event.modifiers, cfg!(target_os = "macos"));
        if let Some(pilot) = &mut self.pilot {
            pilot.observe_wheel(event, self.origin, self.viewport);
        }
        let now = cx.background_executor().now();
        let continuing = self.wheel.zooming(now);
        if self.geometry.is_none() || !self.wheel.observe((dx, dy), intent.zooms(), now) {
            return;
        }
        self.editor.note_tooltip.dismiss_on_viewport_change();
        if let Some(window) = window {
            crate::ui::WindowOverlays::dismiss_tooltips(window, cx);
        }
        self.cancel_reveal();
        self.input(
            "wheel",
            json!({"dx": dx, "dy": dy, "zoom": intent.zooms(), "coasting": self.wheel.coasting()}),
        );
        match intent {
            wheel::Intent::Zoom { rate } => {
                let factor = (dy * rate).exp();
                if self.zoom_refused(continuing, factor) {
                    return;
                }
                self.zoom_by(factor, event.position, wheel_zoom_grace(event.delta), cx);
            }
            wheel::Intent::Scroll => {
                // Wheel deltas follow the content: positive moves it down.
                let (dx, dy) = if event.modifiers.shift && dx == 0.0 {
                    (-dy, 0.0)
                } else {
                    (-dx, -dy)
                };
                let notches = wheel::notches(event.delta);
                let shown = self.scroll;
                (self.wheel.glide).resume(now, [dx, dy], &mut self.scroll);
                let (before, page) = (self.scroll, self.page);
                self.scroll_delta(dx, dy, Some((now, notches)));
                evb_pointer::frames::applied(
                    [self.scroll.left - before.left, self.scroll.top - before.top],
                    notches.is_some(),
                );
                // A notch and a turned page show at once.
                if notches.is_none() && (self.continuous || page == self.page) {
                    (self.wheel.glide).hear(now, before, shown, &mut self.scroll);
                }
            }
        }
        cx.notify();
    }

    /// The frame about to be drawn shows a precise scroll where it is now.
    fn glide(&mut self, cx: &mut Context<Self>) {
        if let Some(geometry) = &self.geometry {
            let now = cx.background_executor().now();
            let before = self.scroll;
            self.wheel.glide.step(now, geometry, &mut self.scroll);
            self.quiet.scrolled |= self.scroll != before;
            self.rested = false;
            cx.notify();
        }
    }

    /// A trackpad pinch zooms at the fingers like a zoom wheel at the pointer.
    fn on_pinch(&mut self, event: &PinchEvent, window: Option<&Window>, cx: &mut Context<Self>) {
        let factor = wheel::pinch_factor(event.delta);
        self.input(
            "pinch",
            json!({"delta": event.delta, "zoom": factor.is_some()}),
        );
        if let Some(factor) = factor
            && self.geometry.is_some()
        {
            let now = cx.background_executor().now();
            let continuing = self.wheel.zooming(now);
            self.wheel.zoom(now);
            if self.zoom_refused(continuing, factor) {
                return;
            }
            self.editor.note_tooltip.dismiss_on_viewport_change();
            if let Some(window) = window {
                crate::ui::WindowOverlays::dismiss_tooltips(window, cx);
            }
            self.cancel_reveal();
            self.zoom_by(factor, event.position, ZOOM_GRACE, cx);
            cx.notify();
        }
    }

    /// The rest of a gesture does not ask again for a zoom that had not enough memory.
    /// Reversing is immediate.
    fn zoom_refused(&self, continuing: bool, factor: f64) -> bool {
        continuing
            && factor > 1.0
            && self.editor.feedback_state().map(|n| n.key()) == Some("zoom.memoryLimited")
    }

    /// Keep the point under `position` in place as the zoom changes.
    fn zoom_by(
        &mut self,
        factor: f64,
        position: Point<Pixels>,
        grace: Duration,
        cx: &mut Context<Self>,
    ) {
        cx.emit(TabEvent::ZoomedAtPointer);
        let pointer = (
            f64::from(f32::from(position.x) - self.origin.0),
            f64::from(f32::from(position.y) - self.origin.1),
        );
        let fallback = self.scale(self.viewport);
        let base_scale = self.geometry.as_ref().map_or(fallback, |geometry| {
            let anchor = geometry.anchor_from_scroll(
                self.scroll,
                (
                    pointer.0 / geometry.viewport_width.max(1.0),
                    pointer.1 / geometry.viewport_height.max(1.0),
                ),
            );
            geometry.scale_for_page(anchor.page, fallback)
        });
        let next = layout::clamp_manual_zoom(base_scale * factor);
        if !grace.is_zero() {
            if self.page_turn_hold.is_some() && self.zoom_hold_before().is_none() {
                self.clear_page_turn_hold();
            }
            let sample = self.gesture.take().and_then(|g| g.sample);
            let settles = Some(cx.background_executor().now() + grace);
            let wait = cx.background_executor().timer(grace);
            let wake = cx.spawn(async move |this, cx| {
                wait.await;
                let _ = this.update(cx, |_, cx| cx.notify());
            });
            self.gesture = Some(ZoomGesture {
                _wake: wake,
                settles,
                sample,
            });
            self.apply_zoom(Zoom::Manual(next), pointer);
        } else {
            self.zoom_to(Zoom::Manual(next), pointer);
        }
    }

    fn end_selection(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.release_held_picture(cx);
        if let Some(Drag::HeldPage(button)) = self.drag {
            if event.button == button {
                self.drag = None;
            }
            return;
        }
        let sample = evb_pointer::current();
        if self
            .editor
            .foreign_annotation_event(sample.source, Some(event.button))
        {
            return;
        }
        let on_field = event.button == MouseButton::Left
            && self.form_press.take().is_some_and(|(id, start)| {
                let moved = event.position - start;
                f32::from(moved.x).hypot(f32::from(moved.y)) < annotations::DRAG_START
                    && self
                        .document
                        .as_ref()
                        .is_some_and(|doc| doc.id == id && doc.text.form_field_at(event.position))
            });
        if let Some(eraser) = &self.editor.eraser {
            if event.button == eraser.button {
                self.erase_to(event.position, &sample);
                self.finish_eraser(cx);
            }
            return;
        }
        if self.release_link_tab(event, cx) {
            self.drag = None;
            cx.notify();
            return;
        }
        if let Some(Drag::Pan(_, button, start)) = self.drag
            && event.button == button
        {
            self.drag = None;
            // A click that moved no page picks nothing, as on empty paper without the hand.
            let moved = event.position - start;
            if button == MouseButton::Left
                && f32::from(moved.x).hypot(f32::from(moved.y)) < annotations::DRAG_START
            {
                self.editor.select(None);
                if on_field {
                    self.tell_form(cx);
                }
            }
            cx.notify();
            return;
        }
        if event.button != MouseButton::Left {
            return;
        }
        if self.capture.active() {
            self.capture.release(event.position, self.page_area());
            cx.notify();
            return;
        }
        if self.release_annotation(event.position, event.modifiers.shift, window, cx) {
            cx.notify();
            return;
        }
        if let Some(drag) = self.drag.take() {
            // A thumb is where the last move put it.
            if let Drag::Area(start, _) = drag {
                // A click without a drag only disarms.
                if self.area.take() == Some(Action::SelectDrawings) {
                    self.select_drawings(start, event.position, event.modifiers.shift);
                } else if self.zoom_to_area(start, event.position) {
                    self.input("zoom-area", json!({"zoom": self.scale(self.viewport)}));
                }
            }
            cx.notify();
            return;
        }
        self.release_text(event.position, cx);
        if on_field
            && self
                .document
                .as_ref()
                .is_some_and(|doc| !doc.text.has_selection())
        {
            self.tell_form(cx);
        }
    }

    /// A new tool owns the next press. A button from the previous notice cannot take it back.
    fn retire_form_notice(&mut self) {
        self.form_press = None;
        self.controls.form_notice = None;
    }

    /// The reader clicked a form field, which nothing here fills in. Said once per document.
    fn tell_form(&mut self, cx: &mut Context<Self>) {
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        if !shared.update(cx, |shared, _| {
            std::mem::replace(&mut shared.form_told, true)
        }) {
            self.controls.form_notice = self.document.as_ref().map(|doc| doc.id);
            cx.notify();
        }
    }

    pub(super) fn on_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.key == "escape" {
            self.form_press = None;
        }
        // Keys in the scan cleanup workspace are its own (A22), its undo included; a dialog's come first.
        if self.accepts_input() && !self.menu_open(cx) && self.scan_key(event, window, cx) {
            cx.stop_propagation();
            return;
        }
        if self.shell_key(event, window, cx) {
            // Enter and Escape are field actions. Leave character input
            // to the OS without forwarding it to the reader shortcuts.
            let entering_text =
                self.controls.entering_page() || self.controls.menu_search_focused(window, cx);
            if !entering_text || event.keystroke.key == "tab" {
                cx.stop_propagation();
            }
            return;
        }
        if self.scan_focused(window) {
            return;
        }
        // Keys in the text review are its own (A25), except PageDown/PageUp outside a text field.
        if self.review_key(event, window, cx) {
            cx.stop_propagation();
            return;
        }
        let review_page_key = self.review_accepts_page_turn(window, cx)
            && matches!(event.keystroke.key.as_str(), "pagedown" | "pageup");
        if self.review_focused(window, cx) && !review_page_key {
            return;
        }
        // Only the reading surface turns a page with Space. GPUI turns
        // Enter/Space on a focused button into one click on key release.
        if !self.focus.is_focused(window) {
            // Match Stable (`usePageShortcuts.ts`): when a toolbar button has
            // keyboard focus from Tab (or Escape returning to the trigger),
            // PageDown/PageUp/Home/End still turn pages while Space and Enter
            // press the focused button. So do the keys a bookmark or search
            // list leaves alone after a click in it.
            let modifiers = event.keystroke.modifiers;
            let in_list = self.tab.sidebar.as_ref().is_some_and(|sidebar| {
                sidebar.focuses.outline.is_focused(window)
                    || sidebar.focuses.list.is_focused(window)
            });
            if self.document.is_some()
                && self.editor.label_draft().is_none()
                && !self.controls.entering_page()
                && self.controls.zoom_popover_field().is_none()
                && !self.controls.menu_open(cx)
                && self.controls.dialog_kind().is_none()
                && !self.is_tool_page()
                && !modifiers.modified()
                && !event.prefer_character_input
                && (in_list
                    || self.controls.toolbar_focus.contains_focused(window, cx)
                    || review_page_key)
            {
                let key = event.keystroke.key.as_str();
                match key {
                    "pagedown" => self.turn(true),
                    "pageup" => self.turn(false),
                    "home" => self.jump(1),
                    "end" => self.jump(self.pages().len()),
                    _ => return,
                }
                self.input(
                    "key",
                    json!({"key": key, "secondary": false, "shift": false}),
                );
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }
        // C3: Shift+F10 or the Menu key opens the canvas context menu at focus.
        if self.editor.label_draft().is_none() && context_menu::is_context_menu_key(event) {
            self.canvas_context_menu_from_keyboard(window, cx);
            cx.stop_propagation();
            return;
        }
        // Local text and composition never enter the document shortcuts or log.
        let modifiers = event.keystroke.modifiers;
        if self.editor.label_draft().is_some()
            || self.document.is_none()
            || modifiers.alt
            || modifiers.control
            || modifiers.platform
            || event.prefer_character_input
        {
            return;
        }
        let key = event.keystroke.key.as_str();
        self.input(
            "key",
            json!({"key":key,"secondary":false,"shift":modifiers.shift}),
        );
        if key == "tab" && !modifiers.function {
            if let Some(bounds) = self.page_hitbox.as_ref().map(|area| area.bounds) {
                let stepped_link = self
                    .document
                    .as_mut()
                    .is_some_and(|doc| doc.text.step_link(modifiers.shift, bounds));
                if stepped_link {
                    self.release_annotation_focus(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                } else if self.step_note_marker(modifiers.shift, bounds, window, cx) {
                    cx.stop_propagation();
                    cx.notify();
                }
            }
            return;
        }
        if let Some(doc) = &mut self.document
            && let Some(link) = doc.text.leave_link()
        {
            cx.notify();
            if key == "enter" {
                if !event.is_held
                    && let Some(target) = doc.text.link_target(link)
                {
                    self.activate_link(target, "keyboard", cx);
                }
                cx.stop_propagation();
                return;
            }
        }
        if self.page_entry_key(key, cx) {
            cx.stop_propagation();
            return;
        }
        if self.annotation_key(key, modifiers.shift, window, cx) {
            return;
        }
        match key {
            "enter" => {
                if matches!(
                    self.editor.tool,
                    Some(editor::Tool::Note | editor::Tool::Text)
                ) {
                    // E069: with the Text or Note tool armed from the keyboard, Enter on the pages
                    // places the draft at the middle of the view, as a click there would.
                    let centre = gpui::point(
                        px(self.origin.0 + (self.viewport.0 / 2.0) as f32),
                        px(self.origin.1 + (self.viewport.1 / 2.0) as f32),
                    );
                    self.note_pointer(centre, false, window, cx);
                    self.finish_label(centre, window, cx);
                }
            }
            "pagedown" if !modifiers.shift => self.turn(true),
            "pageup" => self.turn(false),
            "space" => self.scroll_screen(!modifiers.shift),
            "home" => self.jump(1),
            "end" => self.jump(self.pages().len()),
            "down" => self.scroll_by(0.0, ARROW_STEP),
            "up" => self.scroll_by(0.0, -ARROW_STEP),
            "right" => self.scroll_by(ARROW_STEP, 0.0),
            "left" => self.scroll_by(-ARROW_STEP, 0.0),
            _ => {}
        }
        cx.notify();
    }

    /// Puts `anchor`, which names its page by its number in the document, where it was.
    fn restore_anchor(&mut self, anchor: &Anchor) {
        let geometry = self.layout(self.viewport, self.scale_factor);
        let page = anchor.page.clamp(1, self.pages().len().max(1));
        let anchor = Anchor {
            page: self.geometry_page(page),
            ..self.turn_anchor(Anchor { page, ..*anchor }, false)
        };
        self.scroll = geometry.scroll_for_anchor(&anchor, None);
        self.geometry = Some(geometry);
    }

    fn indicated_page(&self, geometry: &Geometry, scroll: Scroll) -> usize {
        let landed = self.jump_landing == Some(self.page)
            && geometry
                .page_rects
                .get(self.geometry_page(self.page) - 1)
                .is_some_and(|rect| geometry.visible_area(rect, scroll, 0.) > 0.);
        if self.thumb_owns_page() || landed {
            self.page
        } else {
            geometry.page_indicator(scroll, self.page)
        }
    }

    /// Fits the pages to `viewport`. The top edge keeps what it shows.
    fn fit(&mut self, viewport: (f64, f64), scale_factor: f32) -> Arc<Geometry> {
        let first_layout = self.geometry.is_none();
        let mut scale_changed = false;
        if first_layout {
            let same_area = viewport == self.viewport;
            self.viewport = viewport;
            self.scale_factor = scale_factor;
            self.position_page(self.page);
            // A restored, moved or linked view starts at its semantic anchor.
            if let Some(anchor) = self.tab.anchor.take() {
                self.restore_anchor(&anchor);
                if let Some(scroll) = self.tab.reopen_at.take().filter(|_| same_area) {
                    self.scroll = scroll;
                }
                self.jump_landing = self.continuous.then_some(self.page);
                // This size may not show all of it: the next one starts from it again.
                self.resize_anchor = Some(anchor);
            }
        } else {
            // Any scroll or navigation since the last frame commits a new
            // reading point and ends any in-progress resize burst (L03).
            if (self.scroll.left - self.last_scroll.left).abs() > 0.5
                || (self.scroll.top - self.last_scroll.top).abs() > 0.5
            {
                self.resize_anchor = None;
            }
            if viewport != self.viewport || scale_factor != self.scale_factor {
                // Capture the committed reading anchor once at the start of the
                // resize burst so intermediate clamps near the end of a document
                // do not drift the reading point when the window shrinks back (L03).
                let (old_h, old_sf, old_s) = (
                    self.viewport.1,
                    self.scale_factor,
                    self.scale(self.viewport),
                );
                let before = self.held_before(self.centre());
                let anchor = self.resize_anchor.unwrap_or_else(|| self.live_anchor());
                (self.resize_anchor, self.viewport, self.scale_factor) =
                    (Some(anchor), viewport, scale_factor);
                scale_changed = scale_factor != old_sf
                    || (self.scale(viewport) - old_s).abs() > 1e-6
                    || (self.continuous
                        && self.zoom == Zoom::FitHeight
                        && (viewport.1 - old_h).abs() >= 0.01);
                self.restore_anchor(&anchor);
                if scale_changed {
                    self.hold_zoom_or_wait(before);
                }
                self.rested = false;
            }
        }
        let geometry = self.layout(viewport, scale_factor);
        self.scroll = geometry.settled(self.scroll);
        if scale_changed {
            self.withdraw_outdated_zoom_work(Some(&geometry));
        }
        if first_layout {
            self.last_scroll = self.scroll;
        } else {
            let dx = self.scroll.left - self.last_scroll.left;
            let dy = self.scroll.top - self.last_scroll.top;
            if dx.abs() > 0.5 || dy.abs() > 0.5 {
                if dx.abs() > 0.5 {
                    self.scroll_dir.0 = if dx > 0.0 { 1 } else { -1 };
                }
                if dy.abs() > 0.5 {
                    self.scroll_dir.1 = if dy > 0.0 { 1 } else { -1 };
                }
                self.last_scroll = self.scroll;
            }
        }
        if self.continuous {
            self.set_current_page(self.indicated_page(&geometry, self.scroll));
        }
        geometry
    }

    /// The toolbar draws before the pages. When the page area changes, fit the pages first, so the
    /// toolbar shows the zoom and page of this frame.
    fn fit_before_toolbar(&mut self, window: &Window, cx: &gpui::App) {
        self.sync_whiteboard_flow(cx);
        if self.document.is_none() || self.pane.width <= px(0.0) {
            return;
        }
        let area = self.shown_area(window, cx);
        // The sums are of 32-bit floats: less than a hundredth of a pixel is the same size.
        let near = |a: f64, b: f64| (a - b).abs() < 0.01;
        let same = near(area.0, self.viewport.0) && near(area.1, self.viewport.1);
        if area.0 > 0.0 && area.1 > 0.0 && !same {
            self.geometry = Some(self.fit(area, window.scale_factor()));
        } else if self.continuous
            && let Some(geometry) = &self.geometry
        {
            // A fling passes several pages in a frame, so last frame's number is already wrong.
            self.set_current_page(self.indicated_page(geometry, geometry.settled(self.scroll)));
        }
    }

    /// The page area of the frame being drawn, from the pane's size.
    fn shown_area(&self, window: &Window, cx: &gpui::App) -> (f64, f64) {
        let mut height = self.pane.height;
        if self.review_stacked(cx) {
            // The text review below takes half, after its top line.
            height = window.pixel_snap((height - window.pixel_snap(px(1.0))) / 2.0);
        }
        (
            f64::from(self.page_width(window, cx)),
            f64::from(f32::from(height)),
        )
    }

    /// The size of the controls where no window is at hand, for the display the pages were laid
    /// out for.
    fn ui_scale(&self, cx: &gpui::App) -> f32 {
        evb_ui::Look::of(cx).scale_at(self.scale_factor)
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
        let prepare_started = Instant::now();
        let viewport = (
            f64::from(f32::from(bounds.size.width)),
            f64::from(f32::from(bounds.size.height)),
        );
        self.origin = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
        if self.document.is_none() || viewport.0 <= 0.0 || viewport.1 <= 0.0 {
            return Frame::default();
        }
        self.sync_whiteboard_flow(cx);
        let page_before = self.page;
        let layout_started = Instant::now();
        let geometry = self.fit(viewport, scale_factor);
        let mut layout_plan_secs = layout_started.elapsed().as_secs_f64();
        if let Some(hold) = &mut self.page_turn_hold {
            hold.rescale(scale_factor);
        }
        if let Some(doc) = &self.document
            && let Some(h) = &self.page_turn_hold
            && let Some(b) = h.zoom_before()
        {
            if self.page != b.page && self.gesture.is_none() {
                self.hold_picture(HoldKind::Turn(false));
            } else if !h.pressed
                && h.frame.keys.iter().any(|k| {
                    k.revision != doc.revision || k.appearance != doc.appearance_on(k.page)
                })
            {
                self.clear_page_turn_hold();
            }
        }
        if self.page != page_before && (self.sides.sidebar_open() || self.review_open()) {
            cx.notify();
        }
        let now = cx.background_executor().now();
        self.quiet.scrolled &= self.gesture.is_none();
        let (top, height, card) = if self.continuous {
            let row = geometry
                .row_for_page(self.page)
                .map_or(0.0, |r| r.rect.height);
            let card = viewport.1.max(row);
            (self.scroll.top, geometry.content_height, card)
        } else {
            // A row counts as half a view, so that one turn alone is no fast run.
            let (row, rows) = self.row_position(&geometry);
            (row * viewport.1 / 2.0, rows * viewport.1 / 2.0, viewport.1)
        };
        (self.quiet).observe(now, [self.scroll.left, top], height, viewport.1, card);
        let moving = self.quiet.moving(now);
        // As on a scroll: in a fast run the old page would look frozen.
        if !self.continuous && self.quiet.fast {
            self.clear_page_turn_hold();
        }
        let place_started = Instant::now();
        let placed = self.place(&geometry, scale_factor);
        layout_plan_secs += place_started.elapsed().as_secs_f64();
        self.geometry = Some(geometry);
        let places = self.placements(&placed, scale_factor);
        if let Some(gesture) = &mut self.gesture {
            gesture.settles = gesture.settles.filter(|&until| now < until);
        }
        let moving_zoom = self.zoom_settling();
        let asks = self.engine_asks(cx);
        let asks_pages = asks.pages > 0;
        if asks_pages {
            let t = Instant::now();
            // Finish one whole view before sampling again. A pause supersedes
            // unfinished work immediately with the exact final view.
            let mut sample = self.gesture.as_mut().and_then(|g| g.sample.take());
            if sample.is_some()
                && self
                    .document
                    .as_ref()
                    .is_some_and(|d| !d.tiles.held_deferred() && d.tiles.viewport_ready())
                && let Some((before, pages)) = sample.take()
                && let Zoom::Manual(scale) = before.zoom
                && self.same_surface(&before)
            {
                let target = self.scale(viewport);
                let distance = |zoom: f64| (zoom / target).ln().abs();
                if scale != target
                    && self
                        .page_turn_hold
                        .as_ref()
                        .is_none_or(|hold| distance(scale) < distance(f64::from(hold.frame.zoom)))
                {
                    let sharp = self.frame(&pages, bounds, scale_factor, now, cx);
                    if !sharp.waiting && self.page_turn_hold.is_none() {
                        let places = self.placements(&pages, scale_factor);
                        if let Some(frame) = &mut self.last_complete_frame {
                            frame.zoom = scale as f32;
                            frame.places = places;
                            self.hold_picture(HoldKind::Zoom(before));
                        }
                    }
                }
            }
            if !moving_zoom {
                sample = None;
            }
            let wanted = sample.as_ref().map_or(placed.as_slice(), |(_, p)| p);
            let speculative = asks.speculative && !moving_zoom;
            if !self.plan(wanted, viewport, scale_factor, moving, speculative, cx) {
                return self.prepare(bounds, scale_factor, read_notes, cx);
            }
            if moving_zoom
                && let Some(before) = self.held_before(self.centre())
                && let Some(gesture) = &mut self.gesture
            {
                gesture.sample = sample.or_else(|| Some((before, placed.clone())));
            }
            layout_plan_secs += t.elapsed().as_secs_f64();
        }
        let mut frame = self.frame(&placed, bounds, scale_factor, now, cx);
        if !frame.waiting {
            self.gesture = None;
        }
        // A page still opening has one loading mark, and a fast one has none.
        if self.opening_indicator_shown(cx)
            || (matches!(self.status, Status::Presenting) && self.opening_active(cx))
        {
            frame.shell_labels.clear();
        }
        self.start_page_turn_deadline(cx);
        self.quieten(&mut frame, now, cx);
        self.navigation_tick(cx);
        let zoom_held_places = self
            .page_turn_hold
            .as_ref()
            .filter(|hold| self.gesture.is_none() && hold.interactive())
            .map(|hold| hold.frame.places.clone());
        let visible_places = || -> Vec<(Placement, Option<Vec<Bounds<Pixels>>>)> {
            places
                .iter()
                .copied()
                .filter(|place| !frame.suppressed_pages.contains(&place.number))
                .map(|place| {
                    let clip = frame
                        .painted_clips
                        .iter()
                        .find(|(page, _)| *page == place.number)
                        .map(|(_, bands)| bands.clone());
                    (place, clip)
                })
                .collect()
        };
        if let Some(held) = zoom_held_places {
            // A match on the held page is sought where the page now lies, so
            // the picture waits once, for the final place.
            if let Some(mark) = self.mark_to_reveal(cx)
                && held.iter().any(|place| place.number == mark.page)
            {
                let seen = visible_places();
                self.place_text_with_clips(seen, bounds, read_notes);
                if self.reveal_match_in_scope(cx) {
                    return self.prepare(bounds, scale_factor, read_notes, cx);
                }
            }
            self.place_text(&held, bounds, read_notes);
        } else {
            let seen = visible_places();
            self.place_text_with_clips(seen, bounds, read_notes);
            // A search match on a page whose text just arrived comes into view:
            // lay out and plan this frame again from there (once, as the reveal
            // is then done).
            if self.reveal_match_in_scope(cx) {
                return self.prepare(bounds, scale_factor, read_notes, cx);
            }
        }
        if asks_pages {
            self.send_requests(cx);
        }
        if self.page_turn_hold.is_none()
            && let Some(shown) = &mut self.last_complete_frame
        {
            shown.places = places;
        }
        frame.counts.layout_plan_secs = layout_plan_secs;
        self.last_frame_counts = frame.counts;
        let placing = prepare_started.elapsed().as_secs_f64();
        self.last_prepare_ms = placing * 1000.0;
        if moving {
            evb_pointer::frames::view(evb_pointer::frames::View {
                scroll: [self.scroll.left, self.scroll.top],
                placing,
                layout_plan: frame.counts.layout_plan_secs,
                missing: frame.missing,
                ready_rows: frame.counts.ready_rows,
                painted_rows: frame.counts.painted_rows,
            });
        }
        frame
    }

    /// Plan the incoming tab with its own zoom and panels while the old tab is still usable.
    pub(crate) fn prepare_opening_tab(
        &mut self,
        pane: gpui::Size<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // What it has may be for another size: the window can have changed since.
        if self.shows_pages() {
            self.set_pane(pane);
            let (w, h) = self.shown_area(window, cx);
            let bounds = Bounds::new(Default::default(), gpui::size(px(w as f32), px(h as f32)));
            self.prepare(bounds, window.scale_factor(), false, cx);
            // A view that asks for no picture has none to wait for.
            if (self.document.as_ref()).is_some_and(|doc| doc.tiles.viewport_plan().is_empty()) {
                return true;
            }
        }
        self.tab_ready()
    }

    /// Whether choosing this tab shows it whole at once.
    pub(crate) fn tab_ready(&self) -> bool {
        self.silent().is_some()
            || !(self.is_cold()
                || matches!(self.status, Status::Opening)
                || self.shows_pages() && self.waits_for_page())
    }

    /// Whether this tab shows the pages of a document it has read.
    fn shows_pages(&self) -> bool {
        self.silent().is_none()
            && !self.is_cold()
            && !matches!(self.status, Status::Opening)
            && !self.scan_open()
            && !self.is_tool_page()
            && self.document.is_some()
    }

    /// Whether the page to show here still lacks a part of its picture, and nothing stands in for it.
    fn waits_for_page(&self) -> bool {
        self.health.problem.is_none()
            && !self.opening_page_ready()
            && self
                .document
                .as_ref()
                .is_some_and(|doc| !doc.pages.is_empty() && !doc.source.unavailable(self.page))
    }

    /// Whether the picture before a change stays until the new one is whole.
    pub(super) fn holds_last_view(&self) -> bool {
        self.page_turn_hold.is_some()
    }

    /// The page area as last drawn, and its scale factor, once the first page is in it.
    pub(crate) fn drawn_area(&self) -> Option<(Bounds<Pixels>, f32)> {
        let area = (self.page_hitbox.as_ref()).filter(|_| matches!(self.status, Status::Open))?;
        Some((area.bounds, self.scale_factor))
    }

    /// Draws the first view of a document that opened behind another tab, in the area that tab has,
    /// so that the first switch to it shows the page. It is read-ahead: a host whose policy has none
    /// goes without, and memory pressure takes it back (`release_if_hidden`).
    pub(crate) fn draw_behind(
        &mut self,
        bounds: Bounds<Pixels>,
        scale_factor: f32,
        cx: &mut Context<Self>,
    ) {
        if self.geometry.is_none()
            && matches!(self.status, Status::Open)
            && self.ledger.policy().read_ahead
        {
            self.prepare(bounds, scale_factor, false, cx);
        }
    }

    /// Where the placed pages' text and marks sit in the window.
    fn placements(&self, placed: &[Placed], scale_factor: f32) -> Vec<Placement> {
        let pages = self.pages();
        let sf = f64::from(scale_factor);
        placed
            .iter()
            .map(|page| {
                let source = pages[page.page - 1];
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
                    view: source.view_box,
                    matrix,
                    bounds: page.seen(point(px(self.origin.0), px(self.origin.1)), scale_factor),
                }
            })
            .collect()
    }

    fn place_text(&mut self, places: &[Placement], bounds: Bounds<Pixels>, read_notes: bool) {
        self.place_text_with_clips(
            places.iter().copied().map(|place| (place, None)),
            bounds,
            read_notes,
        );
    }

    fn place_text_with_clips(
        &mut self,
        places: impl IntoIterator<Item = (Placement, Option<Vec<Bounds<Pixels>>>)>,
        bounds: Bounds<Pixels>,
        read_notes: bool,
    ) {
        let Some(document) = &mut self.document else {
            return;
        };
        document.text.read_notes = read_notes;
        document.text.djvu_turns = match &document.source {
            Source::Pdf(_) => None,
            Source::Djvu(view) => Some(view.turns.clone()),
        };
        document.text.place_with_clips(places.into_iter());
        document.text.retain_visible_link(bounds);
    }

    /// The pages that meet the viewport, in device pixels.
    fn place(&self, geometry: &Geometry, scale_factor: f32) -> Vec<Placed> {
        self.place_at(geometry, self.scroll, scale_factor)
    }

    /// The pages that meet the viewport at `scroll`, in device pixels.
    fn place_at(&self, geometry: &Geometry, scroll: Scroll, scale_factor: f32) -> Vec<Placed> {
        let sf = f64::from(scale_factor);
        let pages = self.layout_pages();
        let Some((first, last)) = geometry.raster_candidates(scroll, sf) else {
            return Vec::new();
        };
        let (doc_id, pages_gen) = self.layout_identity();
        let base_scale = self.scale(self.viewport);
        self.layout_cache.borrow_mut().prepare_metrics(
            doc_id,
            pages_gen,
            pages,
            self.rotation,
            self.equalize_widths,
            self.normalize_same_shape_outliers(),
            self.view_mode,
        );
        let mut placed = Vec::new();
        let (mut largest, mut most) = (0, None);
        for index in first - 1..last {
            let page = self.page_of(index);
            let Some(placed_page) = self.place_page(geometry, index, page, scroll, base_scale, sf)
            else {
                continue;
            };
            let (width, height) = placed_page.raster;
            let visible = placed_page.viewport_rect(self.viewport, sf);
            if let Some([l, t, r, b]) = tiles::visible_raster(width, height, visible) {
                let area = (r - l) as u64 * (b - t) as u64;
                if area > largest {
                    (largest, most) = (area, Some(page));
                }
                placed.push(placed_page);
            }
        }
        // The most visible raster first: it gets its tiles first.
        if let Some(most) = most {
            placed.sort_by_key(|page| page.page != most);
        }
        placed
    }

    /// `page`, which has the box `index` of `geometry`, at `scroll`.
    fn place_page(
        &self,
        geometry: &Geometry,
        index: usize,
        page: usize,
        scroll: Scroll,
        base_scale: f64,
        sf: f64,
    ) -> Option<Placed> {
        let rect = geometry.page_rects.get(index)?;
        let page_box = self.pages().get(page - 1)?;
        let grid = pixel_grid(rect.width, rect.height, sf);
        let row_scale = geometry.scale_for_page(index + 1, base_scale);
        let mut placed = Placed {
            page,
            origin: (
                ((rect.left - scroll.left) * sf).round() as i64,
                ((rect.top - scroll.top) * sf).round() as i64,
            ),
            raster: (grid.pixel_width, grid.pixel_height),
            scale: row_scale * self.layout_cache.borrow().page_scale(page) * sf,
            rotation: (page_box.rotation + self.rotation) % 360,
            part: None,
        };
        if let Some(([left, top, _, _], scale)) = self.sheet(page) {
            placed.scale *= scale;
            let (width, height) = page_box.turned_size(self.rotation);
            let sheet = pixel_grid(width * placed.scale / sf, height * placed.scale / sf, sf);
            let (w, h) = (i64::from(grid.pixel_width), i64::from(grid.pixel_height));
            let (x, y) = ((left * w as f64).round(), (top * h as f64).round());
            let (x, y) = (x as i64, y as i64);
            placed.origin = (placed.origin.0 + x, placed.origin.1 + y);
            placed.raster = (sheet.pixel_width, sheet.pixel_height);
            placed.part = tiles::visible_raster(
                sheet.pixel_width,
                sheet.pixel_height,
                [-x, -y, w - x, h - y],
            );
        }
        Some(placed)
    }

    fn key(&self, page: &Placed, rect: [u32; 4]) -> Option<TileKey> {
        let document = self.document.as_ref()?;
        if document.source.unavailable(page.page) {
            return None;
        }
        Some(TileKey {
            document: document.id,
            revision: document.revision.clone(),
            exact_placement: self.scale_factor >= 1.5 && matches!(document.source, Source::Pdf(_)),
            appearance: document.appearance_on(page.page as u32),
            page: page.page as u32,
            rotation: page.rotation,
            scale: page.scale.to_bits(),
            raster: page.raster,
            rect,
        })
    }

    /// A bounded whole-page key, independent of the visible sharp tile grid.
    fn page_base(&self, page: &Placed, sharp: &[TileKey], other: &[TileKey]) -> Option<TileKey> {
        let document = self.document.as_ref()?;
        let probe = sharp.iter().find(|key| key.page as usize == page.page)?;
        let covered: u64 = sharp
            .iter()
            .filter(|key| key.same_raster(probe))
            .map(|key| u64::from(key.rect[2]) * u64::from(key.rect[3]))
            .sum();
        let [l, t, r, b] = page.paper();
        let needed = (r - l) as u64 * (b - t) as u64;
        if covered == needed {
            return None;
        }
        let cap = if self.ledger.policy().read_ahead {
            2048
        } else {
            1024
        };
        let available = |key: &TileKey| {
            !key.same_raster(probe)
                && !other.contains(key)
                && !document.tiles.is_thumbnail(key)
                && !document.tiles.refused(key)
        };
        // Keep the existing bounded key through another partial zoom/scroll of the same page.
        if let Some(held) = document.tiles.base_plan().iter().find(|key| {
            key.same_picture(probe) && key.raster.0.max(key.raster.1) <= cap && available(key)
        }) {
            return Some(held.clone());
        }
        let box_ = *document.pages.get(page.page - 1)?;
        // A differently-sized exact key avoids collision with a rail thumbnail or sharp tile.
        (0..3)
            .filter_map(|inset| tiles::bounded_page_base(probe, box_, cap, inset))
            .find(available)
    }

    /// Whether the target zoom fits within the viewport width without overflowing it.
    fn zoom_fits_window(&self) -> bool {
        !matches!(self.zoom, Zoom::Manual(_))
            || self
                .geometry
                .as_ref()
                .is_some_and(|g| g.content_width <= g.viewport_width + 0.5)
    }

    fn plan(
        &mut self,
        placed: &[Placed],
        viewport: (f64, f64),
        scale_factor: f32,
        driven: bool,
        speculative: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let viewport_wanted = self.visible_keys(placed, !speculative);
        let zoom_held = self.zoom_hold_before().is_some();
        if zoom_held
            && !self.zoom_fits_window()
            && let Some(doc) = self.document.as_mut()
        {
            match doc
                .tiles
                .can_coexist_with_held(&viewport_wanted, &mut self.ledger)
            {
                tiles::HeldCoexistence::FitsNow => {}
                tiles::HeldCoexistence::WaitForRelease => {
                    doc.session.plan(
                        &self.page_turn_hold.as_ref().expect("held").frame.keys,
                        None,
                    );
                    return true;
                }
                tiles::HeldCoexistence::CannotCoexist => {
                    return !self.restore_zoom_hold(true, Some(cx));
                }
            }
        }
        let (rail_wanted, rail_overscan, ahead, near, primary_ahead, bases) = if speculative {
            let rail_wanted = self.rail.wanted().to_vec();
            let rail_overscan = self.rail.wanted_overscan().to_vec();
            let mut wanted = viewport_wanted.clone();
            wanted.extend(rail_wanted.iter().cloned());
            let (ahead, near, primary_ahead) =
                self.plan_read_ahead(placed, viewport, scale_factor, &wanted, driven);
            let other: Vec<_> = wanted
                .iter()
                .chain(&rail_overscan)
                .chain(&ahead)
                .cloned()
                .collect();
            let bases = if zoom_held || (self.continuous && driven) {
                Vec::new()
            } else {
                placed
                    .iter()
                    .filter_map(|page| self.page_base(page, &viewport_wanted, &other))
                    .collect()
            };
            (
                rail_wanted,
                rail_overscan,
                ahead,
                near,
                primary_ahead,
                bases,
            )
        } else {
            (Vec::new(), Vec::new(), Vec::new(), 0, 0, Vec::new())
        };
        self.near_ahead = near;
        let mut wanted = viewport_wanted.clone();
        wanted.extend(rail_wanted.iter().cloned());
        let changed = wanted != self.planned;
        if changed {
            self.generation += 1;
            self.planned = wanted;
        }
        if !driven && let Some(document) = self.document.as_mut() {
            document.tiles.rest_at(&viewport_wanted);
        }
        let retry = self.document.as_ref().is_some_and(|document| {
            // Retired tiles gave their bytes back, or another window joined
            // and this one must shed down to its share.
            document.tiles.needs_plan()
                || document.tiles.missing() > 0
                || self.ledger.over_share()
                || document.tiles.base_missing(&self.ledger)
                || document.tiles.base_plan() != bases
        });
        if changed || retry || ahead != self.ahead || rail_overscan != self.rail_overscan {
            self.ahead = ahead.clone();
            self.rail_overscan = rail_overscan.clone();
            if let Some(document) = self.document.as_mut() {
                let whole = !self.continuous || primary_ahead > 0;
                document
                    .tiles
                    .set_paged_ahead(whole.then_some([near.min(primary_ahead), primary_ahead]));
                document.tiles.plan_with_bases(
                    viewport_wanted,
                    rail_wanted,
                    rail_overscan,
                    ahead,
                    bases,
                    &mut self.ledger,
                );
                let tiles = &document.tiles;
                let unmet = match document.source {
                    Source::Djvu(_) => tiles.first_unmet(tiles.viewport_plan()),
                    Source::Pdf(_) => None,
                };
                document.session.plan(&tiles.reader_plan(), unmet);
            }
        }
        true
    }

    fn plan_read_ahead(
        &self,
        placed: &[Placed],
        viewport: (f64, f64),
        scale_factor: f32,
        wanted: &[TileKey],
        active_motion: bool,
    ) -> (Vec<TileKey>, usize, usize) {
        let Some(geometry) = &self.geometry else {
            return (Vec::new(), 0, 0);
        };
        let budget_pages = self.ledger.policy().read_ahead_pages;
        if budget_pages == 0 {
            return (Vec::new(), 0, 0);
        }
        let sf = f64::from(scale_factor);
        let mut seen: std::collections::HashSet<TileKey> = wanted.iter().cloned().collect();
        let mut ahead = Vec::new();
        let dir_y = if self.scroll_dir.1 < 0 { -1 } else { 1 };

        let turns = |page| {
            let (prev, next) = self.view_mode.turn_targets(page, self.pages().len());
            if dir_y < 0 {
                (prev, next)
            } else {
                (next, prev)
            }
        };
        if !self.continuous {
            // At a jump either neighbour is likely. After a turn the row
            // behind us was just on screen, so spend the lead going forward.
            let pages = self.layout_pages();
            let (doc_id, pages_gen) = self.layout_identity();
            let (next, back) = turns(self.page);
            let second = next.and_then(|page| turns(page).0);
            let targets = if self.scroll_dir.1 == 0 {
                [next, back]
            } else {
                [next, second.or(back)]
            };
            let limit = self.ledger.policy().read_ahead_views();
            let mut primary = 0usize;
            for (row_index, target_page) in targets.into_iter().flatten().take(limit).enumerate() {
                let (first, last) = self.view_mode.row_bounds(target_page, pages.len());
                let target_scale = self.scale_for_target(target_page, viewport);
                let target_geom = self.layout_cache.borrow_mut().paged_row_geometry(
                    doc_id,
                    pages_gen,
                    pages,
                    self.rotation,
                    self.equalize_widths,
                    self.view_mode,
                    self.right_to_left(),
                    target_page,
                    target_scale,
                    viewport,
                    scale_factor,
                );
                let target_scroll = target_geom
                    .settled(target_geom.scroll_for_anchor(&Anchor::page_start(1), None));
                for page in first..=last {
                    let Some(placed_page) = self.place_page(
                        &target_geom,
                        page - first,
                        page,
                        target_scroll,
                        target_scale,
                        sf,
                    ) else {
                        continue;
                    };
                    let visible = placed_page.viewport_rect(viewport, sf);
                    for key in self.page_keys(&placed_page, visible, Some(1)) {
                        if seen.insert(key.clone()) {
                            ahead.push(key);
                        }
                    }
                }
                if row_index == 0 {
                    primary = ahead.len();
                }
            }
            let near = ahead.len();
            return (ahead, near, primary);
        }

        let landing = |page| {
            let anchor = self.turn_anchor(Anchor::page_start(page), false);
            let scroll = geometry.settled(geometry.scroll_for_anchor(&anchor, None));
            self.place_at(geometry, scroll, scale_factor)
        };
        let mut near = 0;
        let mut push_placed = |candidates: &[Placed], immediate: bool| {
            let before = ahead.len();
            for page in candidates {
                let visible = page.viewport_rect(viewport, sf);
                for key in self.page_keys(page, visible, Some(dir_y)) {
                    if seen.insert(key.clone()) {
                        ahead.push(key);
                    }
                }
            }
            if immediate {
                near = ahead.len();
            }
            ahead.len() > before
        };

        // A page command lands on the start of the next row, even when
        // most of this page lies between the two views. A wheel clears the
        // landing and goes back to reading the adjoining strips first.
        if self.jump_landing == Some(self.page) && self.scroll_dir.1 != 0 && !active_motion {
            let mut page = self.page;
            for step in 0..self.ledger.policy().read_ahead_views() {
                let (next, back) = turns(page);
                let Some(target) = next.or(back.filter(|_| step == 0 && budget_pages > 1)) else {
                    break;
                };
                page = target;
                push_placed(&landing(page), step == 0);
            }
            // A turn needs the same whole landings as paged mode. Only a
            // scroll needs the adjoining strips and their separate byte cap.
            return (ahead, near, near);
        }

        // 1. Horizontal adjacent tiles when zoomed wider than the viewport.
        let (min_left, max_left) = geometry.visible_horizontal_bounds(self.scroll.top, None);
        if max_left > min_left + 1.0 {
            let right = (self.scroll.left + viewport.0).min(max_left);
            let left = (self.scroll.left - viewport.0).max(min_left);
            let offsets: &[f64] = match self.scroll_dir.0 {
                d if d > 0 => &[right],
                d if d < 0 => &[left],
                _ if active_motion => &[],
                _ => &[right, left],
            };
            for &probe_left in offsets {
                // A pan to the other leaf can travel past one viewport. Keep
                // the adjacent probe first, then one more tile's worth.
                let farther = (probe_left
                    + (probe_left - self.scroll.left).signum() * f64::from(self.options.tile) / sf)
                    .clamp(min_left, max_left);
                let fringe = (self.view_mode != layout::ViewMode::Single && farther != probe_left)
                    .then_some(farther);
                for probe_left in std::iter::once(probe_left).chain(fringe) {
                    if (probe_left - self.scroll.left).abs() > 1.0 {
                        let probe_scroll = Scroll {
                            left: probe_left,
                            ..self.scroll
                        };
                        let mut horiz = self.place_at(geometry, probe_scroll, scale_factor);
                        horiz.sort_by_key(|page| page.page);
                        push_placed(&horiz, true);
                    }
                }
            }
        }

        // 2. Finish the nearer rows first. Keep the same lead at speed,
        // when the first row of the next page has the least time to arrive.
        let max_top = (geometry.content_height - geometry.viewport_height).max(0.0);
        for step in 1..=self.ledger.policy().read_ahead_views() {
            let next_top =
                (self.scroll.top + f64::from(dir_y) * step as f64 * viewport.1).clamp(0.0, max_top);
            if (next_top - self.scroll.top).abs() > 1.0 {
                let mut next_placed = self.place_at(
                    geometry,
                    Scroll {
                        top: next_top,
                        ..self.scroll
                    },
                    scale_factor,
                );
                if dir_y < 0 {
                    next_placed.sort_by_key(|page| std::cmp::Reverse(page.page));
                } else {
                    next_placed.sort_by_key(|page| page.page);
                }
                push_placed(&next_placed, step == 1);
            }
        }

        // Keep the wheel strips first. At rest, finish just the view a
        // Next command will reveal, without requesting the rest of its page.
        let (back, next) = self.view_mode.turn_targets(self.page, self.pages().len());
        if !active_motion
            && self.scroll_dir.1 == 0
            && budget_pages > 1
            && let Some(target) = next.or(back)
            && push_placed(&landing(target), false)
        {
            let primary = ahead.len();
            return (ahead, near, primary);
        }

        // 3. Additional leading-edge pages in scroll direction up to tier depth
        // (1 / 2 / 4 pages; O(budget_pages) page lookups).
        let pages = self.pages();
        if let (Some(first), Some(last)) = (
            placed.iter().map(|p| p.page).min(),
            placed.iter().map(|p| p.page).max(),
        ) {
            let base_scale = self.scale(self.viewport);
            let targets: Vec<usize> = if dir_y < 0 {
                (first.saturating_sub(budget_pages).max(1)..first)
                    .rev()
                    .collect()
            } else {
                ((last + 1)..=(last + budget_pages).min(pages.len())).collect()
            };
            for page in targets {
                let Some(placed_page) =
                    self.place_page(geometry, page - 1, page, self.scroll, base_scale, sf)
                else {
                    continue;
                };
                let [left, _, right, _] = placed_page.viewport_rect(viewport, sf);
                let strip = [left, 0, right, placed_page.raster.1.into()];
                for key in self.page_keys(&placed_page, strip, Some(dir_y)) {
                    if seen.insert(key.clone()) {
                        ahead.push(key);
                    }
                }
            }
        }
        (ahead, near, 0)
    }

    fn turning(&self) -> bool {
        self.scroll_dir.1 != 0 && (!self.continuous || self.jump_landing.is_some())
    }

    /// The one answer for every request, while something moves or after it.
    fn engine_asks(&self, cx: &gpui::App) -> EngineAsks {
        let now = cx.background_executor().now();
        // The page asks anew at every width of a moving sidebar edge, so one thumbnail at a
        // time goes past it.
        let resizing = self.sidebar_dragging(cx);
        let in_flight = self.ledger.policy().in_flight.max(1);
        EngineAsks {
            // While passing fast, keep at most one sharp tile in flight for the
            // current target instead of stopping plans and leaving passed pages wanted.
            pages: if self.quiet.passing {
                1
            } else if self.turning() {
                in_flight
            } else {
                in_flight.min(2)
            },
            speculative: !self.quiet.passing,
            thumbnails: match (self.quiet.passing, resizing) {
                (true, _) => 0,
                (false, true) => 1,
                (false, false) => self.ledger.policy().thumbnail_in_flight.max(1),
            },
            rows_first: resizing,
            idle: (self.rested && !self.quiet.moving(now)).then(|| self.last_input.elapsed()),
        }
    }

    fn send_requests(&mut self, cx: &mut Context<Self>) {
        let asks = self.engine_asks(cx);
        let settled = asks.speculative && !self.zoom_settling();
        let turning = self.turning();
        if self.retry_delayed() || asks.pages == 0 {
            return;
        }
        let generation = self.generation;
        let Some(document) = self.document.as_mut() else {
            return;
        };
        // Do not advance the session generation past a read still owed.
        // Its page is held by the document, and its reply retires the slot.
        if document.tiles.needs_plan() || document.tiles.held_deferred() || document.text.reading()
        {
            return;
        }
        if self.planned.iter().any(|key| {
            let result = self.scan.result.as_ref();
            if result.is_some_and(|r| r.id == key.document) || self.scan.keeps(key) {
                return false;
            }
            let current = key.document == document.id
                || (key.document == scan::media_id(document.id)
                    && self.scan.media.is_some_and(|(page, _)| page == key.page));
            !current || key.appearance != document.appearance_on(key.page)
        }) {
            // A reply for the old plan raced an edit. Prepare the next frame first.
            return;
        }
        // A request starts a process again, but not over and over for the same plan.
        if document.session.process_id() == 0
            && (!document.session.answers() || self.health.start_refused == Some(generation))
        {
            return;
        }
        // SB-T4: expire any thumbnail render that exceeded the 30 s timeout.
        let _ = document
            .tiles
            .expire_timed_out_thumbnails(Instant::now(), &mut self.ledger);
        let mut failed = None;
        let mut retry_base = false;
        let max_in_flight = asks.pages;
        let result = self.scan.result.as_ref();
        let media = self.scan.media;
        let send_tile =
            |document: &mut Document, key: TileKey, next_id: u64| -> Result<bool, String> {
                let optional = document.tiles.is_base(&key);
                let Source::Pdf(slice) = &document.source else {
                    return if optional {
                        document.session.try_render_djvu_base(key, next_id)
                    } else {
                        let preview = document.tiles.is_thumbnail(&key);
                        document
                            .session
                            .render_djvu(key, next_id, preview)
                            .map(|_| true)
                    }
                    .map_err(|error| error.to_string());
                };
                let output = result.filter(|r| r.id == key.document);
                let pages = output.map_or(&document.pages, |r| &r.pages);
                let Some(page) = pages.get(key.page as usize - 1) else {
                    return Err("A tile requests an absent page".to_string());
                };
                let view_box = media
                    .filter(|_| key.document == scan::media_id(document.id))
                    .map_or(page.view_box, |(_, view)| view);
                let (mut matrix, _, _) = page_transform(
                    view_box,
                    page.user_unit,
                    f64::from_bits(key.scale),
                    key.rotation,
                );
                matrix[4] -= f64::from(key.rect[0]);
                matrix[5] -= f64::from(key.rect[1]);
                let mut request = TileRequest {
                    generation: next_id,
                    page: key.page,
                    matrix,
                    width: key.rect[2],
                    height: key.rect[3],
                    exact_placement: key.exact_placement,
                    exact_scans: !document.tiles.is_thumbnail(&key),
                    preview: document.tiles.is_thumbnail(&key),
                    view: document.tiles.unfinished_area(&key),
                    opaque: true,
                    slice: document
                        .changed_pages
                        .get(&key.page)
                        .map_or(slice, |(edited, _)| edited)
                        .clone(),
                };
                if let Some(result) = output {
                    request.slice = json!({"intent": "display"});
                    return result
                        .session
                        .render(key, request, Vec::new(), document.tiles.spans(next_id))
                        .map(|_| true)
                        .map_err(|error| error.to_string());
                }
                if optional {
                    document
                        .session
                        .try_render_base(key, request, document.previews.clone())
                } else {
                    document
                        .session
                        .render(
                            key,
                            request,
                            document.previews.clone(),
                            document.tiles.spans(next_id),
                        )
                        .map(|_| true)
                }
                .map_err(|error| error.to_string())
            };
        // Priority 1 (full-res): visible viewport tiles only.
        while failed.is_none() && document.tiles.visible_in_flight_len() < max_in_flight {
            let next_id = self.tile_request_id.wrapping_add(1);
            let Some(key) = document.tiles.next_visible_request(next_id, &self.ledger) else {
                break;
            };
            self.tile_request_id = next_id;
            if let Err(error) = send_tile(document, key, next_id) {
                failed = Some(error);
                break;
            }
        }
        // Priority 2 (speed review R02.1): dispatch visible page text layer
        // BEFORE offscreen read-ahead tiles or rail thumbnails,
        // so selection/links/search hits never wait behind background decodes in
        // the single FIFO evb-engine pipe.
        let mut started_text = false;
        let read_id = self.tile_request_id.wrapping_add(1);
        if failed.is_none()
            && settled
            && document.tiles.wanted_in_flight() == 0
            && document.tiles.visible_work_done()
            && let Some(query) = document.text.request(read_id, self.page)
        {
            self.tile_request_id = read_id;
            let text_box = document.text.pending_text_box(&document.pages);
            let sent = match &document.source {
                Source::Pdf(_) => document.session.read_viewer_data(read_id, query, text_box),
                Source::Djvu(_) => document.session.read_djvu(read_id, query, text_box),
            };
            if let Err(error) = sent {
                failed = Some(error.to_string());
            } else {
                started_text = true;
            }
        }
        // After a turn, read the coming sharp view before drawing the
        // optional underlay. During scrolling the underlay still comes first.
        if failed.is_none()
            && asks.speculative
            && !started_text
            && let Some(document) = self.document.as_mut()
            // The visible loop above has already enqueued every available
            // tile if there is room. Queue the next landing behind that tail.
            && ((turning && document.tiles.visible_in_flight_len() != 0)
                || (document.tiles.wanted_in_flight() == 0 && document.tiles.visible_work_done()))
            && (turning || !document.tiles.base_pending())
        {
            while document.tiles.in_flight_len() < max_in_flight {
                let next_id = self.tile_request_id.wrapping_add(1);
                let Some(mut key) = document.tiles.next_ahead_request(next_id, &self.ledger) else {
                    break;
                };
                self.tile_request_id = next_id;
                if matches!(document.source, Source::Pdf(_)) {
                    key = document.tiles.take_row(key);
                }
                if let Err(error) = send_tile(document, key, next_id) {
                    failed = Some(error);
                    break;
                }
            }
        }
        // A base can start only when the reader is idle.
        if failed.is_none()
            && settled
            && !started_text
            && let Some(document) = self.document.as_mut()
            && document.tiles.wanted_in_flight() == 0
            && document.tiles.visible_work_done()
        {
            let next_id = self.tile_request_id.wrapping_add(1);
            if let Some(key) = document.tiles.next_base_request(next_id) {
                self.tile_request_id = next_id;
                match send_tile(document, key, next_id) {
                    Ok(true) => {}
                    Ok(false) => {
                        document.tiles.defer_base(next_id);
                        retry_base = true;
                    }
                    Err(error) => failed = Some(error),
                }
            }
        }
        // Priority 5 (SB-T4): separate thumbnail lane with tier concurrency (1/2/4),
        // visible before overscan. Yield to an immediately-started text/zone read so
        // the visible page's text layer never queues behind thumbnails.
        if failed.is_none()
            && !started_text
            && let Some(document) = self.document.as_mut()
            && !document.tiles.base_in_flight()
        {
            while document.tiles.rail_in_flight_len() < asks.thumbnails {
                let next_id = self.tile_request_id.wrapping_add(1);
                let next = if asks.rows_first || document.tiles.base_pending() {
                    let visible = self.rail.wanted();
                    document
                        .tiles
                        .next_priority_rail_request(next_id, visible, &self.ledger)
                } else {
                    document.tiles.next_rail_request(next_id, &self.ledger)
                };
                let Some(key) = next else {
                    break;
                };
                self.tile_request_id = next_id;
                if let Err(error) = send_tile(document, key, next_id) {
                    failed = Some(error);
                    break;
                }
            }
        }
        if let Some(error) = failed {
            self.fault(&error, cx);
        } else if retry_base {
            self.retry_base_after_idle(cx);
        } else if asks.speculative && !started_text {
            self.measure_margins();
            self.link_attachments(cx);
        }
    }

    fn retry_base_after_idle(&mut self, cx: &mut Context<Self>) {
        let Some(doc) = self.document.as_mut() else {
            return;
        };
        if doc.base_retry_task.is_some() {
            return;
        }
        let id = doc.id;
        doc.base_retry_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(50))
                .await;
            let _ = this.update(cx, |viewer, cx| {
                if let Some(doc) = viewer.document.as_mut().filter(|doc| doc.id == id) {
                    doc.base_retry_task = None;
                    viewer.send_requests(cx);
                }
            });
        }));
    }

    fn can_schedule_preview_warm(&self, cx: &gpui::App) -> bool {
        self.can_schedule_preview_warm_for_tier(crate::jobs::host_tier(), cx)
    }

    fn can_schedule_preview_warm_for_tier(
        &self,
        host_tier: crate::jobs::HostTier,
        cx: &gpui::App,
    ) -> bool {
        if !self.pane_visible
            || self.engine_asks(cx).idle.is_none()
            || !self.ledger.policy().read_ahead
            || host_tier == crate::jobs::HostTier::Low
            || !self.options.script.is_empty()
            || self.options.cycles.is_some()
            || self.options.pilot
        {
            return false;
        }
        let Some(doc) = self.document.as_ref() else {
            return false;
        };
        (self.warming_rail() && !doc.pages.is_empty())
            || (matches!(doc.source, Source::Pdf(_))
                && doc.changed_pages.is_empty()
                && doc
                    .preview_cache
                    .as_ref()
                    .is_some_and(|cache| !cache.budget_reached())
                && crate::preview_cache::next_missing_page(
                    self.page,
                    doc.pages.len(),
                    &doc.preview_cached_pages,
                    |page| doc.preview_skip_warm(page),
                )
                .is_some())
    }

    fn warming_rail(&self) -> bool {
        !self.sides.sidebar_open() && self.sidebar_panel() == tab::Panel::Pages
    }

    fn schedule_preview_warm(&mut self, delay: Duration, cx: &mut Context<Self>) {
        if !self.can_schedule_preview_warm(cx) {
            return;
        }
        let Some(doc) = self.document.as_mut() else {
            return;
        };
        if doc.idle_preview_in_flight.is_some() || !doc.preview_writing_pages.is_empty() {
            return;
        }
        let doc_id = doc.id;
        doc._preview_warm_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |viewer, cx| {
                if delay == crate::preview_cache::SIDEBAR_PREWARM_DELAY && viewer.warming_rail() {
                    cx.notify();
                }
                viewer.dispatch_next_idle_preview(doc_id, cx);
            });
        }));
    }

    fn dispatch_next_idle_preview(&mut self, doc_id: u64, cx: &mut Context<Self>) {
        if !self.can_schedule_preview_warm(cx) {
            return;
        }
        let Some(idle) = self.engine_asks(cx).idle else {
            return;
        };
        if let Some(remaining) = crate::preview_cache::IDLE_DELAY.checked_sub(idle)
            && !remaining.is_zero()
        {
            self.schedule_preview_warm(remaining, cx);
            return;
        }
        let Some(document) = self.document.as_mut().filter(|d| d.id == doc_id) else {
            return;
        };
        if document.idle_preview_in_flight.is_some()
            || !document.preview_writing_pages.is_empty()
            || document.session.process_id() == 0
            || document
                .preview_cache
                .as_ref()
                .is_none_or(|cache| cache.budget_reached())
        {
            return;
        }
        if document.tiles.in_flight_len() > 0 || document.tiles.rail_in_flight_len() > 0 {
            self.schedule_preview_warm(Duration::from_millis(250), cx);
            return;
        }
        let Source::Pdf(slice) = &document.source else {
            return;
        };
        if !document.changed_pages.is_empty() {
            return;
        }
        let Some(page) = crate::preview_cache::next_missing_page(
            self.page,
            document.pages.len(),
            &document.preview_cached_pages,
            |page| document.preview_skip_warm(page),
        ) else {
            return;
        };
        let key = document
            .idle_preview_key(page)
            .expect("selected a drawable preview");
        let page_box = document.pages[page as usize - 1];
        let (width, height) = key.raster;
        let (matrix, _, _) = page_transform(
            page_box.view_box,
            page_box.user_unit,
            f64::from_bits(key.scale),
            key.rotation,
        );
        let next_id = self.tile_request_id.wrapping_add(1);
        self.tile_request_id = next_id;
        let request = TileRequest {
            generation: next_id,
            page,
            matrix,
            width,
            height,
            exact_placement: false,
            exact_scans: false,
            preview: true,
            view: None,
            opaque: true,
            slice: slice.clone(),
        };
        if document
            .session
            .render(key.clone(), request, Vec::new(), Vec::new())
            .is_ok()
        {
            document.idle_preview_in_flight = Some((next_id, key));
        }
    }

    fn load_cached_disk_preview(
        &mut self,
        doc_id: u64,
        page_num: u32,
        disk_key: TileKey,
        cache: Arc<crate::preview_cache::DocCache>,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = self.document.as_mut().filter(|d| d.id == doc_id) else {
            return;
        };
        if !doc.preview_loading_pages.insert(page_num) {
            return;
        }
        cx.spawn(async move |this, cx| {
            let decoded = cx
                .background_executor()
                .spawn(async move { cache.read_page_bgra(page_num) })
                .await;
            let _ = this.update(cx, |viewer, cx| {
                let Some(doc) = viewer.document.as_mut().filter(|d| d.id == doc_id) else {
                    return;
                };
                doc.preview_loading_pages.remove(&page_num);
                let Ok((w, h, bgra)) = decoded else {
                    doc.preview_cached_pages.remove(&page_num);
                    doc.preview_refused_bytes.remove(&page_num);
                    return;
                };
                let Some(buffer) = image::RgbaImage::from_raw(w, h, bgra) else {
                    return;
                };
                let key = TileKey {
                    raster: (w, h),
                    rect: [0, 0, w, h],
                    ..disk_key
                };
                let Some(image) = page_picture(buffer) else {
                    return;
                };
                if doc
                    .tiles
                    .insert_cached_thumbnail(key.clone(), image, &mut viewer.ledger)
                {
                    doc.preview_refused_bytes.remove(&page_num);
                    cx.notify();
                } else if !doc.tiles.has_exact_or_larger_thumbnail(&key) {
                    doc.preview_refused_bytes.insert(page_num, key.bytes());
                }
            });
        })
        .detach();
    }

    /// The page list's picture of `page` as it is now: its edits and its turn.
    fn small_picture(&self, page: usize) -> Option<(TileKey, Arc<RenderImage>)> {
        let wanted = self.thumbnail_key_for(page - 1, crate::preview_cache::PREVIEW_WIDTH_PX)?;
        let (key, image) = self.document.as_ref()?.tiles.thumbnail_image(&wanted)?;
        key.same_picture(&wanted)
            .then(|| (key.clone(), Arc::clone(image)))
    }

    fn frame(
        &mut self,
        placed: &[Placed],
        bounds: Bounds<Pixels>,
        scale_factor: f32,
        now: Instant,
        cx: &mut Context<Self>,
    ) -> Frame {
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
            area: match self.drag {
                Some(Drag::Area(start, end)) => Some(Bounds::from_corners(
                    point(start.x.min(end.x), start.y.min(end.y)),
                    point(start.x.max(end.x), start.y.max(end.y)),
                )),
                _ => None,
            },
            ..Frame::default()
        };
        let page_plans: Vec<_> = placed
            .iter()
            .map(|page| {
                (
                    page,
                    self.key(page, [0, 0, 0, 0]),
                    self.page_keys(page, page.viewport_rect(self.viewport, f64::from(sf)), None)
                        .collect::<Vec<_>>(),
                )
            })
            .collect();
        let generation = self.shown_generation();
        let damaged_pictures = self.damaged_picture_pages();
        let Some(document) = self.document.as_mut() else {
            return frame;
        };
        let doc_id = document.id;
        if document.tiles.needs_base_paint() {
            let frame_keys: Vec<_> = page_plans
                .iter()
                .flat_map(|(_, _, keys)| keys.iter().cloned())
                .collect();
            document
                .tiles
                .prepare_base_paint(&frame_keys, &mut self.ledger);
        }
        let count_rows = cfg!(test) || self.pilot.is_some() || evb_pointer::frames::on();
        let summary_inputs: Vec<Option<(&TileKey, &[TileKey])>> = page_plans
            .iter()
            .map(|(_, probe, page_keys)| {
                let probe = probe.as_ref()?;
                (!document.tiles.refused(probe)).then_some((probe, page_keys.as_slice()))
            })
            .collect();
        let summaries = document.tiles.summarize_frame(&summary_inputs);
        let mut all_complete = !page_plans.is_empty() && !document.tiles.held_deferred();
        let mut cannot_draw = false;
        let mut page_bounds_list = Vec::with_capacity(page_plans.len());
        for ((page, probe, _), summary) in page_plans.iter().zip(&summaries) {
            let page_bounds = page.seen(bounds.origin, sf);
            frame.pages.push(page_bounds);
            page_bounds_list.push(page_bounds);
            let Some(probe) = probe else {
                all_complete = false;
                cannot_draw = true;
                continue;
            };
            let Some(summary) = summary else {
                all_complete = false;
                cannot_draw = true;
                frame.refused.push((probe.clone(), page_bounds));
                continue;
            };
            if count_rows {
                frame.counts.ready_rows += summary.ready_rows;
            }
            if !summary.all_ready {
                all_complete = false;
                frame.waiting = true;
            }
        }
        let pressed = self
            .page_turn_hold
            .as_ref()
            .is_some_and(|hold| hold.pressed);
        let live = self.gesture.is_some() && !all_complete && !cannot_draw && !pressed;
        let holding =
            !live && self.page_turn_hold.is_some() && !cannot_draw && !(all_complete && !pressed);
        // Change the held picture and its hit positions together, once per new fit.
        let mut refit = holding
            && frame.waiting
            && !pressed
            && self.resize_anchor.is_some()
            && self.page_turn_hold.as_ref().is_some_and(|hold| {
                hold.frame.pages != frame.pages
                    && hold
                        .zoom_before()
                        .is_some_and(|b| b.scale_factor == scale_factor)
            });
        let suppress_missing =
            self.gesture.is_none() && self.update_quiet(frame.waiting, holding, now);
        if !holding {
            let bare = page_plans.iter().zip(&summaries);
            let bare = bare
                .filter(|(_, summary)| summary.as_ref().is_some_and(|it| live || !it.all_ready));
            let bare: Vec<usize> = bare.map(|((page, ..), _)| page.page).collect();
            // The small picture of the page list lies under what is still missing.
            let without = (bare.iter().copied())
                .filter(|page| self.small_picture(*page).is_none())
                .collect();
            self.hydrate_previews(without, cx);
            for (page, ..) in &page_plans {
                if bare.contains(&page.page)
                    && let Some((key, image)) = self.small_picture(page.page)
                {
                    let ((x, y), (w, h)) = (page.origin, page.raster);
                    let sheet = to_logical(x as f64, y as f64, f64::from(w), f64::from(h));
                    frame.images.push((sheet, image, Some(key)));
                }
            }
        }
        let Some(document) = self.document.as_mut() else {
            return frame;
        };
        // D33 complete reveal: paint a visible page's sharp raster as a
        // complete set (always painted even while scrolling fast); otherwise
        // show a neutral sheet while fast scrolling or keep stand-ins / shell.
        for (((page, probe, page_keys), page_bounds), summary) in
            page_plans.into_iter().zip(page_bounds_list).zip(summaries)
        {
            let (Some(probe), Some(summary)) = (probe, summary) else {
                continue;
            };
            let (x, y) = (page.origin.0 as f64, page.origin.1 as f64);
            if !live && summary.all_ready {
                if count_rows {
                    frame.counts.painted_rows += summary.ready_rows;
                }
                if document.tiles.damaged(&probe) || damaged_pictures.contains(&probe.page) {
                    frame.damaged.push((probe.page, page_bounds));
                }
                if page_keys.iter().any(|key| key.revision == probe.revision) {
                    document.page_settled(probe.page, generation);
                }
                for key in page_keys {
                    if let Some(image) = document.tiles.image(&key) {
                        let [tx, ty, tw, th] = key.rect.map(f64::from);
                        frame.images.push((
                            to_logical(x + tx, y + ty, tw, th),
                            Arc::clone(image),
                            Some(key),
                        ));
                    }
                }
                continue;
            }
            let mut settled = false;
            let mut partial = false;
            let reveal = if live {
                document.tiles.gesture_picture(&probe)
            } else {
                document.tiles.reveal_page_with_summary(
                    &probe,
                    &page_keys,
                    &summary,
                    suppress_missing,
                    self.zoom_waiting_sharp,
                    refit.then(|| page.viewport_rect(self.viewport, f64::from(sf))),
                )
            };
            refit &= matches!(reveal, PageReveal::StandIns(_));
            match reveal {
                PageReveal::Suppressed => {
                    frame.missing += page_keys.len();
                    frame.suppressed_pages.push(page.page);
                    continue;
                }
                PageReveal::Complete(sharp) => {
                    frame.missing += page_keys.len() - sharp.len();
                    partial = !summary.has_painted_same_raster && !sharp.is_empty();
                    if count_rows {
                        frame.counts.painted_rows += summary.ready_rows;
                    }
                    let mut painted_rects = Vec::with_capacity(sharp.len());
                    for (key, image) in sharp {
                        settled = settled || key.revision == probe.revision;
                        let [tx, ty, tw, th] = key.rect.map(f64::from);
                        let rect = to_logical(x + tx, y + ty, tw, th);
                        // The bands say where the page is seen, too.
                        let seen = page.part.map_or(rect, |_| rect.intersect(&page_bounds));
                        painted_rects.push(seen);
                        frame.images.push((rect, image.clone(), Some(key.clone())));
                    }
                    merge_painted_rects(&mut painted_rects);
                    frame.painted_clips.push((page.page, painted_rects));
                }
                PageReveal::StandIns(stand_ins) => {
                    frame.missing += page_keys.len();
                    for (key, image) in stand_ins {
                        let same_revision = key.revision == probe.revision;
                        settled |= same_revision;
                        let delta_rot = (360 + page.rotation - key.rotation) % 360;
                        let (rect, (rw, rh)) = tiles::rotate_rect(key.rect, key.raster, delta_rot);
                        // Zoom preserves PDF coordinates. After a page edit even the paper
                        // can have changed size, so fit the previous picture to the new sheet.
                        let (sx, sy) = match document.source {
                            Source::Pdf(_) if same_revision => {
                                let ratio = page.scale / f64::from_bits(key.scale);
                                (ratio, ratio)
                            }
                            Source::Pdf(_) | Source::Djvu(_) => (
                                f64::from(page.raster.0) / f64::from(rw.max(1)),
                                f64::from(page.raster.1) / f64::from(rh.max(1)),
                            ),
                        };
                        let [tx, ty, tw, th] = rect.map(f64::from);
                        let painted_image = if delta_rot == 0 {
                            image.clone()
                        } else {
                            let cache_key = (key.clone(), delta_rot);
                            document
                                .rotated_stand_ins
                                .entry(cache_key)
                                .or_insert_with(|| {
                                    rotate_render_image(image, delta_rot)
                                        .unwrap_or_else(|| image.clone())
                                })
                                .clone()
                        };
                        let rect = to_logical(x + tx * sx, y + ty * sy, tw * sx, th * sy);
                        if !refit || rect.intersects(&bounds) {
                            frame.images.push((rect, painted_image, Some(key.clone())));
                        }
                    }
                }
                PageReveal::Shell => {
                    frame.missing += page_keys.len();
                    let label: gpui::SharedString = document
                        .labels
                        .label(page.page)
                        .unwrap_or_else(|| page.page.to_string())
                        .into();
                    frame.shell_labels.push((page_bounds, label));
                }
            }
            if document.tiles.damaged(&probe) || damaged_pictures.contains(&probe.page) {
                frame.damaged.push((probe.page, page_bounds));
            }
            if partial {
                document.tiles.counts.partial_visible_tile_frames += 1;
            }
            if settled {
                document.page_settled(probe.page, generation);
            }
        }
        if placed.iter().any(|page| page.part.is_some()) {
            let clips = frame.images.iter().map(|(.., key)| {
                let page = (placed.iter().zip(&frame.pages))
                    .find(|(page, _)| key.as_ref().is_some_and(|k| k.page as usize == page.page));
                page.map_or_else(Bounds::default, |(_, seen)| *seen)
            });
            frame.clips = clips.collect();
        }
        if all_complete && !pressed && self.margins.zoom_before.take().is_some() {
            // The bars of this frame have the old number: number and page change in the next one.
            if let Some(hold) = &self.page_turn_hold {
                hold.show(&mut frame);
            }
            let viewer = cx.entity_id();
            cx.defer(move |cx| cx.notify(viewer));
        } else if (all_complete && !pressed) || refit {
            let shown = (!frame.images.is_empty()).then(|| HeldFrame {
                document_id: Some(doc_id),
                zoom: frame.zoom,
                scale_factor,
                origin: self.origin,
                keys: frame
                    .images
                    .iter()
                    .filter_map(|(_, _, k)| k.clone())
                    .collect(),
                // `prepare` adds them once this frame's text is placed.
                places: Vec::new(),
                pages: frame.pages.clone(),
                clips: frame.clips.clone(),
                images: frame
                    .images
                    .iter()
                    .map(|(b, img, _)| (*b, Arc::clone(img)))
                    .collect(),
            });
            if refit {
                let mut shown = shown.expect("covered view");
                document
                    .tiles
                    .set_held(shown.keys.clone(), &mut self.ledger);
                shown.places = self.placements(placed, scale_factor);
                self.page_turn_hold.as_mut().expect("resizing").frame = shown;
            } else {
                self.zoom_waiting_sharp = false;
                self.last_complete_frame = shown;
                self.end_page_turn_hold(false);
            }
        } else if cannot_draw {
            // The page shows its error and Retry at once.
            self.clear_page_turn_hold();
        } else if live {
            frame.shell_labels.clear();
        } else if let Some(hold) = &self.page_turn_hold {
            hold.show(&mut frame);
        } else {
            // What is on screen is not whole: nothing to come back to.
            self.last_complete_frame = None;
        }
        frame
    }

    /// Marks painted tile keys, advances active and closing tile drains,
    /// and returns retired GPU images that are no longer held by a fade.
    pub(super) fn retire_painted_tiles(
        &mut self,
        keys: &[TileKey],
        cx: &mut Context<Self>,
    ) -> Vec<Arc<RenderImage>> {
        let mut dropped = Vec::new();
        if let Some(document) = self.document.as_mut() {
            let mut first = 0;
            for key in keys {
                first += u32::from(document.tiles.painted(key, &mut self.ledger));
            }
            evb_pointer::frames::uploads(first);
            dropped.extend(document.tiles.frame_painted(&mut self.ledger));
            dropped.append(&mut document.dropped_stand_ins);
        }
        // A picture still fading out leaves the atlas when its fade ends.
        self.retire_stretched();
        dropped.append(&mut self.retired_stand_ins);
        for tiles in &mut self.closing {
            dropped.extend(tiles.frame_painted(&mut self.ledger));
        }
        dropped.retain(|image| !self.holds_picture(image));
        let had_closing = !self.closing.is_empty();
        self.closing.retain(|tiles| tiles.draining() > 0);
        if had_closing && self.closing.is_empty() {
            let line = json!({"event": "drained", "ledger": self.ledger_json()});
            self.record(line);
            self.advance_script(cx);
        }
        dropped
    }

    /// After the canvas painted: mark painted tiles, drain retired ones,
    /// log a rest, and return the images the window may drop.
    fn painted(
        &mut self,
        mut keys: Vec<TileKey>,
        refused: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<Arc<RenderImage>> {
        if !keys.is_empty() {
            self.painted_frames += 1;
        }
        keys.extend(self.rail.take_painted());
        let dropped = self.retire_painted_tiles(&keys, cx);
        self.released = !dropped.is_empty();
        self.check_rest(refused, window, cx);
        if self.rested {
            self.healthy();
        }
        dropped
    }

    /// For the two-window diagnostic. Count successful page draws, never
    /// thumbnail-only frames, and wait for outstanding read-ahead too.
    pub(crate) fn settled_paint(&self) -> Option<(u64, Value)> {
        let document = self.document.as_ref()?;
        (self.painted_frames > 0
            && self.rested
            && !self.planned.is_empty()
            && !document.source.unavailable(self.page)
            && document.tiles.at_rest()
            && document.tiles.in_flight_len() == 0
            && document.tiles.draining() == 0)
            .then(|| (self.painted_frames, self.ledger_json()))
    }

    fn ledger_json(&self) -> Value {
        let pool = self.ledger.pool();
        json!({"cpu": self.ledger.cpu(), "gpu": self.ledger.gpu(), "leases": self.ledger.leases(),
            "peak": [self.ledger.peak().0, self.ledger.peak().1], "empty": self.ledger.is_empty(),
            "share": self.ledger.share(), "windows": pool.windows(),
            "pool": [pool.totals().0, pool.totals().1], "poolPeak": [pool.peak().0, pool.peak().1]})
    }

    fn check_rest(&mut self, refused: bool, window: &Window, cx: &mut Context<Self>) {
        if self.rested || self.zoom_settling() {
            return;
        }
        let Some(document) = &self.document else {
            return;
        };
        if !document.tiles.at_rest() {
            return;
        }
        if refused || document.source.unavailable(self.page) {
            if matches!(self.status, Status::Presenting) {
                self.commit_open(cx);
                return;
            }
            self.rested_unavailable = true;
            self.rested = true;
            self.health.clear_rest_watch();
            self.record(json!({"event": "unavailable", "page": self.page}));
            self.advance_script(cx);
            return;
        }
        if self.planned.is_empty() {
            return;
        }
        if let Some(document) = &mut self.document {
            document.tiles.retire_other_scales(&mut self.ledger);
            if !document.rotated_stand_ins.is_empty() {
                document
                    .dropped_stand_ins
                    .extend(document.rotated_stand_ins.drain().map(|(_, image)| image));
            }
        }
        // A first tile can be white margin. Dismiss the marker after the
        // visible plan has painted, and wait for that clean frame before
        // logging rest. `check_rest` runs during paint,
        // where GPUI ignores `cx.notify()`, so returning while `rested` stays
        // false keeps `busy()` true and triggers the dismissal repaint via
        // `request_animation_frame()`.
        if matches!(self.status, Status::Presenting) {
            self.commit_open(cx);
            return;
        }
        self.rested_unavailable = false;
        self.rested = true;
        cx.defer(crate::default_app::document_rested);
        if self.log.is_some() {
            let document = self.document.as_ref().expect("checked");
            let line = self.rest_record(document, window, cx);
            self.record(line);
        }
        self.advance_script(cx);
        self.tidy_later(cx);
    }

    fn rest_record(&self, document: &Document, window: &Window, cx: &gpui::App) -> Value {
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
        let client = window.viewport_size();
        let mut line = json!({
            "event": "rest",
            "document": document.id,
            "page": self.page,
            "zoom": self.scale(self.viewport),
            "fit": format!("{:?}", self.zoom),
            "rotation": self.rotation,
            "continuous": self.continuous,
            "viewMode": format!("{:?}", self.view_mode),
            "equalizeWidths": self.equalize_widths,
            "hand": self.hand,
            "annotationInventory": self.shared().and_then(|shared| shared.read(cx).inventory().map(|inv| inv.to_json())),
            "label": document.labels.label(self.page),
            "thumbnails": self.rail.logged(),
            "rail": self.rail.logged_bounds(),
            "searchMark": self.current_mark_json(),
            "scaleFactor": self.scale_factor,
            "clientSize": [f32::from(client.width), f32::from(client.height)],
            "viewport": [self.viewport.0, self.viewport.1],
            "viewportOrigin": [self.origin.0, self.origin.1],
            "scroll": [self.scroll.left, self.scroll.top],
            "pages": pages,
            "tiles": document.tiles.len(),
            "missing": document.tiles.missing(),
            "counts": {"requests": document.tiles.counts.requests,
                "railRequests": document.tiles.counts.rail_requests,
                "delivered": document.tiles.counts.delivered,
                "stale": document.tiles.counts.stale, "refused": document.tiles.counts.refused,
                "evicted": document.tiles.counts.evicted,
                "partialVisibleTileFrames": document.tiles.counts.partial_visible_tile_frames},
            "ledger": self.ledger_json(),
            "buttons": self.buttons.iter()
                .chain(self.edit_buttons.iter())
                .chain(self.style_buttons.iter())
                .chain(self.sidebar_bounds.iter().map(|(name, bounds)| (*name, *bounds)).collect::<Vec<_>>().iter())
                .filter(|(name, _)| !name.is_empty())
                .map(|(name, bounds)| {
                    let rect = [bounds.origin.x, bounds.origin.y, bounds.size.width, bounds.size.height]
                        .map(|value| f64::from(f32::from(value)));
                    (name.to_string(), json!(rect))
                })
                .collect::<serde_json::Map<String, Value>>(),
            "sinceInputMs": (self.last_input.elapsed().as_secs_f64() * 1e5).round() / 100.0,
            "prepareMs": (self.last_prepare_ms * 1000.0).round() / 1000.0,
            "notice": self.editor.notice_json(),
            // M18: the page list's selection and the open dialog.
            "pageSelection": self.rail.selection.iter().collect::<Vec<_>>(),
            "pageCount": self.pages().len(),
            // M18: the document's metadata as this view shows it.
            "metadata": document.edits.as_ref().map(|edits| {
                fn titles(items: &[Value]) -> Vec<Value> {
                    items.iter().map(|item| json!([item["title"], item["pageIndex"],
                        titles(item["items"].as_array().map(Vec::as_slice).unwrap_or(&[]))])).collect()
                }
                let metadata = edits.metadata();
                json!({"opening": metadata.opening.map(|opening| opening.0),
                    "bookmarks": metadata.bookmarks.as_deref().map(titles),
                    "labelsDirty": edits.labels_dirty(), "dirty": edits.dirty()})
            }),
            "outlineSelected": self.tab.sidebar.as_ref().and_then(|s| s.outline.cursor().cloned()),
            "dialog": self.dialog_json(cx),
            "selected": self.selected_json(),
            "choices": self.controls.choices(cx),
            "notes": self.note_bounds.iter().map(|(id, (bounds, replies))| {
                let rect = [bounds.origin.x, bounds.origin.y, bounds.size.width, bounds.size.height]
                    .map(|value| f64::from(f32::from(value)));
                (id.clone(), json!({"rect": rect, "replies": replies}))
            }).collect::<serde_json::Map<String, Value>>(),
        });
        line["layoutPlanMs"] =
            json!((self.last_frame_counts.layout_plan_secs * 1e6).round() / 1000.0);
        line["readyRows"] = json!(self.last_frame_counts.ready_rows);
        line["paintedRows"] = json!(self.last_frame_counts.painted_rows);
        line["railScroll"] = json!(self.rail.scroll_top());
        line["railDropping"] = json!(self.rail.dropping_slot());
        line["railBlankRows"] = json!(self.rail.blank_rows());
        if let Source::Djvu(view) = &document.source {
            let counts = view.counters;
            line["djvu"] = json!({"epoch": counts.epoch, "componentReads": counts.component_reads,
                "decodes": counts.decodes, "retainedBytes": counts.retained_bytes});
        }
        line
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

    /// Synchronously clones an already-open document handle for a split pane or
    /// cross-window tab move so Frame 1 renders without an async `Status::Opening` flash.
    pub(in crate::viewport) fn opened_clone(&self) -> Option<Opened> {
        let doc = self.document.as_ref()?;
        Some(Opened {
            grant: doc.grant.clone(),
            lease: doc.lease.clone(),
            path: doc.path.clone(),
            revision: doc.revision.to_string(),
            pages: doc.pages.clone(),
            reader: Arc::clone(&doc.reader),
            source: doc.source.clone(),
            file: None,
        })
    }

    /// Clones visible painted tiles into independent `RenderImage`s (distinct
    /// `ImageId`s so pane teardown never evicts the source pane's GPU sprite).
    pub(in crate::viewport) fn clone_visible_stand_ins(&self) -> Vec<(TileKey, Arc<RenderImage>)> {
        let Some(doc) = self.document.as_ref() else {
            return Vec::new();
        };
        doc.tiles
            .snapshot_visible_tiles()
            .into_iter()
            .filter_map(|(key, image)| clone_render_image(image).map(|cloned| (key, cloned)))
            .collect()
    }

    /// Whether every tile of the visible plan is ready to paint on this render frame, or the
    /// reader refused to draw it. The page list fills in later.
    pub(in crate::viewport) fn opening_page_ready(&self) -> bool {
        let Some(document) = &self.document else {
            return false;
        };
        document.tiles.viewport_answered()
    }

    /// The one commit of an open, as a browser commits a navigation. Until it
    /// runs, a Start page and the window around it stay as they were; then the
    /// page, the names, the menus and Recent Files change together.
    fn commit_open(&mut self, cx: &mut Context<Self>) -> bool {
        if !matches!(self.status, Status::Presenting) {
            return false;
        }
        self.status = Status::Open;
        self.view_event("open");
        self.controls.dismiss_start_after_open();
        cx.notify();
        let Some(path) = self.saved_path(cx).map(std::path::Path::to_path_buf) else {
            return true;
        };
        if std::mem::take(&mut self.tab.record_recent) {
            crate::workspace::session::opened_file(&path, cx);
            // A position sent before the entry existed was dropped.
            self.remember(cx);
        }
        cx.emit(TabEvent::FileOpened(path));
        true
    }

    #[cfg(test)]
    pub(crate) fn first_view_ready_for_test(&self) -> bool {
        self.opening_page_ready()
    }

    #[cfg(test)]
    pub(crate) fn painted_a_page_for_test(&self) -> bool {
        self.painted_frames > 0
    }

    /// Stands in for the first painted page: inert test readers never deliver one.
    #[cfg(test)]
    pub(crate) fn commit_open_for_test(&mut self, cx: &mut Context<Self>) {
        self.commit_open(cx);
    }

    /// Delivers the planned tiles, as the reader's replies would.
    #[cfg(test)]
    pub(crate) fn upload_planned_tiles_for_test(&mut self, cx: &mut Context<Self>) {
        let image = page_picture(image::RgbaImage::from_pixel(
            4,
            4,
            image::Rgba([240, 240, 240, 255]),
        ))
        .unwrap();
        let ledger = &mut self.ledger;
        let doc = self.document.as_mut().expect("document");
        // Ids do not start at zero; only the latest ones can be outstanding.
        for id in self.tile_request_id.saturating_sub(64)..=self.tile_request_id {
            if let tiles::Delivery::Ready(key) = doc.tiles.delivered(id, true, ledger) {
                doc.tiles.uploaded(&key, Arc::clone(&image), ledger);
            }
        }
        for _ in 0..self.planned.len() {
            self.tile_request_id = self.tile_request_id.wrapping_add(1);
            let Some(key) = doc.tiles.next_visible_request(self.tile_request_id, ledger) else {
                break;
            };
            let _ = doc.tiles.delivered(self.tile_request_id, true, ledger);
            doc.tiles.uploaded(&key, Arc::clone(&image), ledger);
        }
        cx.notify();
    }

    /// Commits once the first page can be painted, or an error stands in for it.
    /// A view that is not on screen has nobody watching and does not wait.
    pub(crate) fn commit_open_if_ready(&mut self, cx: &mut Context<Self>) -> bool {
        (!self.pane_visible || !self.presenting_first_picture()) && self.commit_open(cx)
    }

    /// Whether this view is waiting on the first visible tiles of a newly opened
    /// document (so an empty white sheet must not replace the prior Start surface
    /// or show a premature page number).
    pub(in crate::viewport) fn presenting_first_picture(&self) -> bool {
        matches!(self.status, Status::Presenting) && self.waits_for_page()
    }

    pub(in crate::viewport) fn opening_active(&self, cx: &gpui::App) -> bool {
        application::pending(cx) > 0
            || matches!(self.status, Status::Opening)
            || self.presenting_first_picture()
    }

    pub(in crate::viewport) fn opening_indicator_shown(&self, cx: &gpui::App) -> bool {
        self.opening_active(cx) && self.opening_delay.is_shown()
    }

    pub(in crate::viewport) fn opening_in_progress(&self, cx: &gpui::App) -> bool {
        self.opening_active(cx) || self.controls.picking()
    }

    pub(in crate::viewport) fn keeping_start_while_opening(&self, cx: &gpui::App) -> bool {
        self.controls.start_page_shown
            && ((self.document.is_none()
                && (matches!(self.status, Status::Opening) || application::pending(cx) > 0))
                || matches!(self.status, Status::Presenting))
    }

    pub(crate) fn tab_busy_active(&self, cx: &gpui::App) -> bool {
        self.shared().is_some_and(|shared| shared.read(cx).busy())
    }

    pub(crate) fn tab_busy_shown(&self, cx: &gpui::App) -> bool {
        self.tab_busy_active(cx) && self.tab_busy_loading.is_shown()
    }

    /// Keeps the shared 300 ms loading-indicator reveal timers synchronized
    /// across opening, busy work, search, dialogs and scan preview so fast loads never flash.
    pub(super) fn sync_loading_delays(&mut self, cx: &mut Context<Self>) {
        let opening_active = self.opening_active(cx);
        self.opening_delay.active(opening_active, cx);
        let busy_active = self.raw_busy_or_saving(cx);
        self.busy_loading.active(busy_active, cx);
        let working = self.working(cx).is_some();
        self.working_loading.active(working, cx);
        let tab_busy = self.tab_busy_active(cx);
        self.tab_busy_loading.active(tab_busy, cx);
        let searching = self.search_is_running(cx);
        self.search_loading.active(searching, cx);
        let review_held = self.review_held(cx);
        self.review_loading.active(review_held, cx);
        let choices_due = self.scan_open() && self.scan_loading(cx);
        self.scan_choices_loading.active(choices_due, cx);
        crate::assistant::runtime::sync_checking_delay(cx);
    }

    #[cfg(test)]
    fn zoom_label(&self) -> String {
        self.zoom_text(&Strings::new(0))
    }

    pub(in crate::viewport) fn format_zoom_pct(strings: &Strings, pct: i64) -> String {
        strings
            .text("scanCleanup.preview.zoomValue")
            .replace("{zoom}", &pct.to_string())
    }

    fn zoom_text(&self, strings: &Strings) -> String {
        let no_fit = !matches!(self.zoom, Zoom::Manual(_))
            && (self.viewport.0 <= 0.0 || self.viewport.1 <= 0.0);
        if self.document.is_none() || matches!(self.status, Status::Opening) || no_fit {
            return "–".into();
        }
        Self::format_zoom_pct(strings, self.shown_zoom_percent())
    }

    /// Hide margins changes the zoom by itself: the number waits for the page.
    pub(super) fn shown_zoom_percent(&self) -> i64 {
        (self.margins.zoom_before).unwrap_or_else(|| self.zoom_percent())
    }

    /// The zoom in whole percent, a half rounded up, as every surface shows it. It is the zoom the
    /// reader asked for, also while the sharp picture of the zoom before is still on screen.
    fn zoom_percent(&self) -> i64 {
        (self.scale(self.viewport) * 100.0).round() as i64
    }
}

/// Swaps red and blue in place: straight RGBA in, BGRA out.
pub fn rgba_to_bgra(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
}

#[cfg(test)]
thread_local! {
    pub(in crate::viewport) static FAIL_PAGE_PICTURE: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Upload a page raster with a repeated edge texel. Tiles and their keys
/// still name the original unpadded logical rectangle.
fn page_picture(buffer: image::RgbaImage) -> Option<Arc<RenderImage>> {
    #[cfg(test)]
    if FAIL_PAGE_PICTURE.with(std::cell::Cell::take) {
        return None;
    }
    let (width, height) = buffer.dimensions();
    let (w, h, bytes) = page_raster::pad_bgra(width, height, buffer.into_raw())?;
    let image = image::RgbaImage::from_raw(w, h, bytes)?;
    Some(Arc::new(RenderImage::new([image::Frame::new(image)])))
}

/// The white paper of a page on the canvas, with the shadow of the Electron reader: its offset
/// and blur scale with the page (#2516). The reader and Scan Cleanup both draw their sheets here.
fn paint_paper(window: &mut Window, page: Bounds<Pixels>, zoom: f32) {
    let shadow = [BoxShadow {
        #[expect(clippy::disallowed_methods, reason = "document: colour")]
        color: hsla(0.0, 0.0, 0.0, 0.18),
        offset: point(px(0.0), px(zoom)),
        blur_radius: px(4.0 * zoom),
        spread_radius: px(0.0),
        inset: false,
    }];
    #[expect(clippy::disallowed_methods, reason = "document: paint")]
    window.paint_drop_shadows(page, Corners::default(), &shadow);
    #[expect(clippy::disallowed_methods, reason = "document: colour, paint")]
    window.paint_quad(fill(page, rgb(0xffffff)));
}

fn paint_page_picture(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    corners: Corners<Pixels>,
    image: Arc<RenderImage>,
) -> Result<(), String> {
    let frame = image.size(0);
    if frame.width.0 < 3 || frame.height.0 < 3 {
        return Err("page picture is missing its edge border".into());
    }
    let (x, w) = page_raster::outer_axis(
        f32::from(bounds.origin.x),
        f32::from(bounds.size.width),
        (frame.width.0 - 2) as u32,
    );
    let (y, h) = page_raster::outer_axis(
        f32::from(bounds.origin.y),
        f32::from(bounds.size.height),
        (frame.height.0 - 2) as u32,
    );
    let outer = Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
    window
        .paint_image(bounds, outer, corners, image, 0, false)
        .map_err(|error| format!("{error:#}"))
}

/// Clones a BGRA `RenderImage` into a fresh `RenderImage` with its own
/// `ImageId`, so a split or moved pane can drop its stand-in without evicting
/// the source pane's texture from the same window's sprite atlas.
fn clone_render_image(image: &RenderImage) -> Option<Arc<RenderImage>> {
    let size = image.size(0);
    let bytes = image.as_bytes(0)?;
    let width = u32::try_from(size.width.0).ok()?;
    let height = u32::try_from(size.height.0).ok()?;
    let buffer = image::RgbaImage::from_raw(width, height, bytes.to_vec())?;
    Some(Arc::new(RenderImage::new([image::Frame::new(buffer)])))
}

/// Rotates a BGRA `RenderImage` by 90°, 180°, or 270° clockwise for rotated
/// stand-in display (V-R08), preserving BGRA channel order.
fn rotate_render_image(image: &RenderImage, delta_degrees: u16) -> Option<Arc<RenderImage>> {
    let size = image.size(0);
    let bytes = image.as_bytes(0)?;
    let width = u32::try_from(size.width.0).ok()?;
    let height = u32::try_from(size.height.0).ok()?;
    let source = image::RgbaImage::from_raw(width, height, bytes.to_vec())?;
    let rotated = match delta_degrees % 360 {
        90 => image::imageops::rotate90(&source),
        180 => image::imageops::rotate180(&source),
        270 => image::imageops::rotate270(&source),
        _ => source,
    };
    Some(Arc::new(RenderImage::new([image::Frame::new(rotated)])))
}

impl Viewer {
    fn can_select_page_text(&self, window: &Window, cx: &gpui::App) -> bool {
        self.document.is_some()
            && !crate::assistant::panel::has_open_guide(
                window.window_handle().window_id().as_u64(),
                cx,
            )
            && !self.scan_open()
            && !self.converting()
            && self.dialog_kind().is_none()
    }

    fn select_page_text(
        &mut self,
        doc_id: u64,
        runs: &[crate::selection::layer::PublishedRun],
        data: Option<&accesskit::ActionData>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.can_select_page_text(window, cx)
            && let Some(accesskit::ActionData::SetTextSelection(selection)) = data
            && let Some(doc) = &mut self.document
            && doc.id == doc_id
        {
            let accepted =
                crate::selection::layer::resolve_text_selection(&doc.text, runs, selection)
                    .is_some_and(|(anchor, focus)| doc.text.select_accessible(anchor, focus));
            if !accepted {
                // Foreign or obsolete positions do not replace a current selection.
                if ![selection.anchor, selection.focus]
                    .iter()
                    .all(|pos| runs.iter().any(|run| run.contains(*pos)))
                {
                    return;
                }
                doc.text.clear();
                self.editor.feedback_key("common.selectionUnavailable");
            }
            doc.text.leave_link();
            self.release_annotation_focus(window, cx);
            window.focus(&self.focus, cx);
            if accepted {
                // SetTextSelection submits a range atomically. A caret has no markup.
                self.apply_armed_markup(cx);
            }
            cx.notify();
        }
    }
}

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::ui::motion::note_window_renderer(window);
        #[cfg(test)]
        self.render_count.set(self.render_count.get() + 1);
        // Commit BEFORE building toolbar, status bar, and opening overlay on the
        // exact frame the visible tiles are ready to paint, so the opening
        // indicator is never drawn on top of the painted page.
        self.commit_open_if_ready(cx);
        self.dismiss_obsolete_ocr(window, cx);
        self.sync_loading_delays(cx);
        self.load_pictures(cx);
        self.load_label_pictures(cx);
        if self.controls.take_menu_stale() {
            self.commit_inline_editors(window, cx);
            self.close_menu(window, cx);
        }
        self.sync_inline_editors(window, cx);
        // Only shown tabs render (`health.rs`); a view shown again takes
        // its share back, and the others shed to the new split.
        self.health.last_render = Some(Instant::now());
        if !self.rested {
            self.sync_rest_watch(cx);
        }
        if self.ledger.set_hidden(false) {
            cx.refresh_windows();
        }
        self.resume_if_cold(cx);
        let entity = cx.entity();
        let settings = &cx.global::<Settings>().active;
        let dark = settings.dark;
        let theme = Theme::new(dark);
        // Voice speaks a stable node on appearance, not on each redraw.
        if self.editor.announce_saved && self.shows_unsaved(cx) {
            self.editor.announce_saved = false;
        }
        let saved = self.editor.announce_saved.then(|| {
            div().id("save-complete").absolute().message(
                Voice::Status,
                settings.strings.text("status.allSaved").to_owned(),
            )
        });
        let pages = settings.strings.text("sidebar.pages").to_owned();
        let hint_text = self.capture.hint(&settings.strings).or_else(|| {
            let key = match self.area? {
                Action::SelectDrawings => "annotations.selectDrawingsHint",
                _ => "zoom.zoomToAreaHint",
            };
            Some(settings.strings.text(key).to_owned())
        });
        let opening = self.opening_indicator(window, cx);
        let showing_opening = opening.is_some();
        // Note windows contribute only the current frame's controls.
        self.edit_buttons.clear();
        // Keep `self.page` (and geometry on resize/Undo) current before review elements
        // prepaint, including in inactive split panes and fullscreen where SharedToolbar does not run.
        self.fit_before_toolbar(window, cx);
        if !self.sides.sidebar_open() {
            self.warm_closed_rail(window, cx);
        }
        let review_stacked = self.review_stacked(cx);
        let review = self.review_element(window, cx);
        let scan = self.scan_element(window, cx);
        let djvu_banner = self.djvu_banner(window, cx);
        if djvu_banner.is_none() {
            self.sidebar_bounds.remove("djvu-banner-convert");
            self.sidebar_bounds.remove("djvu-banner-dismiss");
        }
        let page_surface = self.page_surface(window, cx);
        let modal = self.dialog_overlay(window, cx);
        let in_area = scan.is_none() && page_surface.is_none() || modal.is_some();
        let (opening_in_area, opening_on_modal) = if in_area {
            (opening, None)
        } else {
            (None, opening)
        };
        let hint = hint_text.map(|hint_text| {
            div()
                .id("zoom-area-hint")
                .message(Voice::Status, hint_text.clone())
                .absolute()
                .top(px(8.0))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    div()
                        .px_3()
                        .py_1()
                        .rounded_full()
                        .bg(theme.overlay)
                        .border_1()
                        .border_color(theme.border)
                        .child(hint_text),
                )
        });
        // GPUI invokes the document's accessibility callback after the
        // canvas has prepainted, so it sees exactly this frame's placements.
        let accessible = Rc::new(Cell::new(
            None::<(
                u64,
                usize,
                f32,
                Layer,
                crate::pilot_edit::NoteEdits,
                PageLabels,
            )>,
        ));
        let links = Rc::new(Cell::new(Vec::new()));
        let text_runs = Rc::new(std::cell::OnceCell::<(
            u64,
            Vec<crate::selection::layer::PublishedRun>,
        )>::new());
        let reading = self.document.is_some() && scan.is_none();
        // A conversion's dialog holds the focus while it covers the view.
        let conversion = self.conversion_dialog(cx);
        #[expect(clippy::disallowed_methods, reason = "document: cursor")]
        let area = div()
            .id("pages")
            .role(Role::Document)
            .aria_label(pages)
            .when(reading && conversion.is_none(), |area| {
                area.track_focus(&self.focus)
            })
            .when(self.can_select_page_text(window, cx), |area| {
                let text_runs = text_runs.clone();
                let entity = entity.clone();
                area.on_a11y_action(
                    accesskit::Action::SetTextSelection,
                    move |data, window, cx| {
                        if let Some((doc_id, runs)) = text_runs.get() {
                            entity.update(cx, |viewer, cx| {
                                viewer.select_page_text(*doc_id, runs, data, window, cx)
                            });
                        }
                    },
                )
            })
            .capture_any_mouse_down(cx.listener(|viewer, _, window, cx| {
                if viewer.review_open() {
                    viewer.clear_review_selection(false, window, cx);
                }
            }))
            .a11y_synthetic_children({
                let accessible = accessible.clone();
                let links = links.clone();
                let text_runs = text_runs.clone();
                let strings = cx.global::<Settings>().active.strings.clone();
                move |builder| {
                    if let Some((id, page, scale, text, note, labels)) = accessible.take() {
                        let (actions, runs) =
                            text.accessible(id, page, scale, note, &strings, &labels, builder);
                        links.set(actions);
                        let _ = text_runs.set((id, runs));
                    }
                }
            })
            .map(|area| Self::primary_pointer(area, cx))
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .when(!review_stacked, |el| el.h_full())
            .when(review_stacked, |el| el.w_full())
            .overflow_hidden()
            .when(matches!(self.drag, Some(Drag::Pan(..))), |area| {
                area.cursor(gpui::CursorStyle::ClosedHand)
            })
            .when(
                self.hand && !matches!(self.drag, Some(Drag::Pan(..))),
                |area| area.cursor(gpui::CursorStyle::OpenHand),
            )
            .when(
                self.capture.active()
                    || self.area.is_some()
                    || matches!(self.drag, Some(Drag::Area(..))),
                |area| area.cursor(gpui::CursorStyle::Crosshair),
            )
            .bg(theme.canvas)
            .on_scroll(cx.listener(|viewer, event: &ScrollEvent, window, cx| {
                // AppKit uses Touch for trackpad momentum.
                let palm = !cfg!(target_os = "macos")
                    && event.source == gpui::ScrollSource::Touch
                    && viewer.editor.pen_down();
                if !viewer.capture.active()
                    && !viewer.editor.inking()
                    && viewer.editor.eraser.is_none()
                    && !palm
                {
                    viewer.on_wheel(event, Some(window), cx);
                }
            }))
            // GPUI's `on_pinch` drops a pinch after a key press until the
            // pointer moves, and trackpad fingers need not move it.
            .capture_pinch(cx.listener(|viewer, event: &PinchEvent, window, cx| {
                if !viewer.capture.active()
                    && !viewer.editor.inking()
                    && viewer.editor.eraser.is_none()
                    && !viewer.editor.pen_down()
                    && viewer
                        .page_hitbox
                        .as_ref()
                        .is_some_and(|page| page.is_hovered_at(event.position, window))
                {
                    viewer.on_pinch(event, Some(window), cx);
                }
            }))
            .child(
                canvas(
                    {
                        let entity = entity.clone();
                        move |bounds, window, cx| {
                            let scale_factor = window.scale_factor();
                            let page = window.insert_hitbox(bounds, HitboxBehavior::Normal);
                            entity.update(cx, |viewer, cx| {
                                viewer.page_hitbox = Some(page);
                                viewer.scroll_selection(bounds, window);
                                let mut frame = viewer.prepare(
                                    bounds,
                                    scale_factor,
                                    window.is_a11y_active(),
                                    cx,
                                );
                                let mouse = window.mouse_position();
                                viewer.text_hitboxes = (viewer.document.iter())
                                    .flat_map(|doc| doc.text.text_boxes(mouse))
                                    .map(|area| window.insert_hitbox(area, HitboxBehavior::Normal))
                                    .collect();
                                viewer.multiply_highlights(&mut frame, window);
                                if window.is_a11y_active()
                                    && let Some(document) = &viewer.document
                                {
                                    let mut notes = document
                                        .edits
                                        .as_ref()
                                        .map(|edits| edits.note_edits(&document.pages))
                                        .unwrap_or_default();
                                    notes.remarks = document.remarks(
                                        &cx.global::<Settings>().active.strings,
                                        viewer.editor.note_tooltip.keyboard_focused_id(),
                                    );
                                    accessible.set(Some((
                                        document.id,
                                        viewer.page,
                                        scale_factor,
                                        document.text.clone(),
                                        notes,
                                        document.labels.clone(),
                                    )));
                                }
                                let mut notices = if frame.held {
                                    Vec::new()
                                } else {
                                    viewer.page_notices(&frame, bounds, window, cx)
                                };
                                if !frame.held
                                    && viewer.page_turn_hold.is_none()
                                    && !viewer.quiet.on
                                {
                                    notices.extend(viewer.whiteboard_strip(bounds, window, cx));
                                }
                                let strip = frame.strip.take().map(|strip| {
                                    strip.element(bounds, &mut viewer.quiet.room, window, cx)
                                });
                                (frame, notices, strip)
                            })
                        }
                    },
                    move |_area, (frame, notices, strip), window, cx| {
                        // A note card that passes under the pointer does not take the scroll.
                        let pages = entity.clone();
                        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                            let here = phase.capture() && _area.contains(&event.position);
                            if here && pages.read(cx).wheel.holds() {
                                pages.update(cx, |viewer, cx| {
                                    viewer.on_wheel(event, Some(window), cx)
                                });
                                cx.stop_propagation();
                            }
                        });
                        evb_pointer::frames::painting(|| evb_pointer::frames::Limits {
                            low_power: cx.power_mode() == gpui::PowerMode::LowPower,
                            hot: matches!(
                                cx.thermal_state(),
                                gpui::ThermalState::Serious | gpui::ThermalState::Critical
                            ),
                            active: window.is_window_active(),
                            scale: window.scale_factor(),
                        });
                        for page in &frame.pages {
                            paint_paper(window, *page, frame.zoom);
                        }
                        for (page, label) in &frame.shell_labels {
                            paint_shell_page_label(*page, _area, label, window, cx);
                        }
                        for highlight in &frame.highlights {
                            highlight.paint_on_paper(window);
                        }
                        let picture = crate::app_log::interactions_enabled()
                            .then(|| frame.picture_kind(strip.is_some()));
                        let mut keys = Vec::with_capacity(frame.images.len());
                        // G08: a tile that cannot be painted is reported, not left white.
                        let mut failures = Vec::new();
                        let mut failed_rows: Vec<(u32, u32)> = Vec::new();
                        for (index, (bounds, image, key)) in frame.images.into_iter().enumerate() {
                            let mask = frame.clips.get(index).map(|b| ContentMask { bounds: *b });
                            match window.with_content_mask(mask, |window| {
                                paint_page_picture(window, bounds, Corners::default(), image)
                            }) {
                                Ok(()) => keys.extend(key),
                                Err(_) if entity.read(cx).pilot.is_some() => std::process::exit(74),
                                Err(error) => {
                                    if let Some(key) = key {
                                        let row = (key.page, key.rect[1]);
                                        if !failed_rows.contains(&row) {
                                            failed_rows.push(row);
                                        }
                                    }
                                    failures.push(error);
                                }
                            }
                        }
                        if !failed_rows.is_empty() {
                            let actual =
                                frame.counts.painted_rows.saturating_sub(failed_rows.len());
                            entity.update(cx, |viewer, _| {
                                viewer.last_frame_counts.painted_rows = actual;
                            });
                            evb_pointer::frames::painted_rows(actual);
                        }
                        if let Some(area) = frame.area {
                            #[expect(
                                clippy::disallowed_methods,
                                reason = "document: colour, paint"
                            )]
                            window.paint_quad(
                                fill(area, hsla(0.58, 0.6, 0.5, 0.18))
                                    .border_widths(px(1.0))
                                    .border_color(hsla(0.58, 0.6, 0.45, 0.9)),
                            );
                        }
                        #[cfg(test)]
                        entity.update(cx, |viewer, cx| {
                            viewer.painted_marks = match &viewer.page_turn_hold {
                                Some(hold) if frame.held => {
                                    if viewer.has_active_search_marks(cx) {
                                        hold.marks.len()
                                    } else {
                                        0
                                    }
                                }
                                _ if frame.held => 0,
                                _ => viewer.with_search_marks(cx, |marks| {
                                    viewer.document.as_ref().map_or(0, |document| {
                                        (marks.iter())
                                            .filter(|mark| document.text.mark_visible(mark))
                                            .count()
                                    })
                                }),
                            };
                        });
                        let painted_annotations = {
                            let viewer = entity.read(cx);
                            if let Some(document) = &viewer.document {
                                viewer.text_pointer(window, &entity, frame.held, cx);
                                if frame.held {
                                    if let Some(hold) = viewer
                                        .page_turn_hold
                                        .as_ref()
                                        .filter(|hold| hold.frame.document_id == Some(document.id))
                                    {
                                        let painted = viewer.paint_held_annotations(
                                            window,
                                            &hold.frame.places,
                                            cx,
                                        );
                                        // A search closed meanwhile takes its marks along.
                                        if viewer.has_active_search_marks(cx) {
                                            for (place, quads, current) in &hold.marks {
                                                paint_mark(window, *place, quads, *current);
                                            }
                                        }
                                        painted
                                    } else {
                                        Vec::new()
                                    }
                                } else {
                                    let painted = viewer.paint_annotations(window, cx);
                                    viewer.paint_review_highlight(window, theme, cx);
                                    viewer.with_search_marks(cx, |marks| {
                                        document.text.paint(window, marks);
                                    });
                                    painted
                                }
                            } else {
                                Vec::new()
                            }
                        };
                        #[cfg(test)]
                        entity.update(cx, |viewer, _| {
                            viewer.painted_annotation_pages = painted_annotations;
                        });
                        #[cfg(not(test))]
                        let _ = painted_annotations;
                        for mut notice in notices {
                            notice.paint(window, cx);
                        }
                        let quiet = strip.is_some() || entity.read(cx).quiet.on;
                        if let Some(mut strip) = strip {
                            strip.paint(window, cx);
                        }
                        let viewer = entity.read(cx);
                        if viewer.document.is_some() {
                            viewer.paint_scrollbar(window, &theme);
                        }
                        if viewer.capture.active() {
                            viewer.paint_capture(_area, theme, dark, window);
                        }
                        // Focus and activation address the same link in this pane.
                        for (node, press) in links.take() {
                            for action in [accesskit::Action::Focus, accesskit::Action::Click] {
                                let entity = entity.clone();
                                let press = press.clone();
                                window.on_a11y_action(node, action, move |_, window, cx| {
                                    entity.update(cx, |viewer, cx| {
                                        let key = match &press {
                                            Press::Link(key) => *key,
                                            Press::Annotation { id, focusable } => {
                                                if action == accesskit::Action::Click {
                                                    viewer.activate_note_row(
                                                        id.clone(),
                                                        true,
                                                        window,
                                                        cx,
                                                    );
                                                } else if *focusable {
                                                    viewer.focus_note_marker(id, window, cx);
                                                }
                                                return;
                                            }
                                        };
                                        let Some(doc) = &mut viewer.document else {
                                            return;
                                        };
                                        if doc.text.link_bounds(key).is_none() {
                                            return;
                                        }
                                        let Some(target) = doc.text.link_target(key) else {
                                            return;
                                        };
                                        if action == accesskit::Action::Focus {
                                            viewer.focus_link(key, window, cx);
                                        } else {
                                            doc.text.leave_link();
                                            viewer.activate_link(target, "a11y", cx);
                                        }
                                    });
                                });
                            }
                        }
                        if entity.read(cx).pilot.is_some() {
                            entity.read(cx).observe_paint(&keys, _area, window, cx);
                        }
                        let dropped = entity.update(cx, |viewer, cx| {
                            let refused = frame
                                .refused
                                .iter()
                                .any(|(key, _)| key.page as usize == viewer.page);
                            let dropped = viewer.painted(keys, refused, window, cx);
                            if let Some(picture) = picture {
                                viewer.observe_painted_page(
                                    if failures.is_empty() {
                                        picture
                                    } else {
                                        "paint-error"
                                    },
                                    showing_opening,
                                    frame.missing,
                                    frame.zoom,
                                    window.is_window_active(),
                                    cx,
                                );
                            }
                            viewer.note_paint(failures, cx);
                            dropped
                        });
                        #[cfg(test)]
                        let dropped_ptrs: Vec<usize> = dropped
                            .iter()
                            .map(|img| Arc::as_ptr(img) as usize)
                            .collect();
                        for image in dropped {
                            let _ = window.drop_image(image);
                        }
                        #[cfg(test)]
                        if !dropped_ptrs.is_empty() {
                            entity.update(cx, |viewer, _| {
                                viewer.dropped_image_ptrs.extend(dropped_ptrs);
                            });
                        }
                        let busy = entity.read(cx).busy();
                        if busy || quiet {
                            window.request_animation_frame();
                        }
                        if entity.update(cx, |viewer, _| viewer.wheel.glide.asks()) {
                            let pages = entity.clone();
                            window.on_next_frame(move |_, cx| {
                                pages.update(cx, |viewer, cx| viewer.glide(cx));
                            });
                        }
                    },
                )
                .size_full(),
            )
            .children(opening_in_area)
            .children(djvu_banner)
            .children(self.scrollbar_page_bubble(theme, window, cx))
            .children(self.image_controls(cx))
            .children(self.note_window(cx))
            .children(self.note_marker_tooltip(window, cx))
            .children(self.link_tooltip(window, cx))
            .children(self.fullscreen_page_editor(window, cx))
            .children(self.page_entry_mark(window, cx))
            .children(self.capture_controls(theme, window, cx))
            .children(self.capture_flash(theme));
        Self::reader_input(div().id("viewer"), cx)
            .when(!reading && conversion.is_none(), |view| {
                view.role(Role::Group)
                    .aria_label(if scan.is_some() {
                        cx.global::<Settings>()
                            .active
                            .strings
                            .text("scanCleanup.button")
                            .to_owned()
                    } else {
                        cx.global::<Settings>()
                            .active
                            .strings
                            .text("status.noFileOpen")
                            .to_owned()
                    })
                    .track_focus(&self.focus)
            })
            .size_full()
            .flex()
            .flex_col()
            .relative()
            .bg(theme.chrome)
            .text_color(theme.text)
            .child(match scan {
                Some(scan) => div().flex().flex_row().flex_1().min_h_0().child(scan),
                None => div().relative().flex().flex_row().flex_1().min_h_0().child(
                    div()
                        .id("reading-area")
                        .ml(self.sidebar_to_come(window, cx))
                        .relative()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .h_full()
                        .when(review_stacked, |el| el.flex_col())
                        .when(!review_stacked, |el| el.flex_row())
                        .child(area)
                        .children(review),
                ),
            })
            .children(saved)
            .children(hint)
            .children(page_surface)
            .children(opening_on_modal)
            .child(crate::ui::stop_place::watch())
            .children(modal)
            .children(self.crop_hint(theme, window, cx))
            .children(conversion)
            .children(self.review_menu_layer(window, cx))
    }
}

impl Viewer {
    /// The keys, side buttons, drops and field actions of a reader, for its pages and for the
    /// sidebar that stands outside them.
    fn reader_input(
        element: gpui::Stateful<gpui::Div>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        element
            .on_key_down(cx.listener(Self::on_key))
            // The mouse's side buttons step through the reading history of the view under them.
            .on_mouse_down(
                MouseButton::Navigate(gpui::NavigationDirection::Back),
                cx.listener(|viewer, _: &MouseDownEvent, window, cx| {
                    viewer.platform(
                        crate::shell::commands::Action::Reader(
                            crate::shell::catalog::Command::NavigateBack,
                        ),
                        window,
                        cx,
                    )
                }),
            )
            .on_mouse_down(
                MouseButton::Navigate(gpui::NavigationDirection::Forward),
                cx.listener(|viewer, _: &MouseDownEvent, window, cx| {
                    viewer.platform(
                        crate::shell::commands::Action::Reader(
                            crate::shell::catalog::Command::NavigateForward,
                        ),
                        window,
                        cx,
                    )
                }),
            )
            .on_action(
                cx.listener(|viewer, _: &field::NextMatch, _, cx| viewer.step_match(true, cx)),
            )
            .on_action(
                cx.listener(|viewer, _: &field::PreviousMatch, _, cx| viewer.step_match(false, cx)),
            )
            .on_drop(cx.listener(|viewer, paths: &gpui::ExternalPaths, _, cx| {
                if viewer.accepts_input() {
                    if viewer.is_combine_page() {
                        viewer.combine_add_paths(paths.paths().to_vec(), cx);
                    } else {
                        cx.emit(TabEvent::Dropped(paths.paths().to_vec()));
                    }
                }
            }))
            .on_action(cx.listener(|viewer, _: &field::CommitNote, window, cx| {
                viewer.target_focused_note(window, cx);
                viewer.commit_note(window, cx)
            }))
            .on_action(cx.listener(|viewer, _: &field::CancelNote, window, cx| {
                if viewer.focus.contains_focused(window, cx)
                    && viewer.target_focused_note(window, cx)
                {
                    viewer.escape_note(window, cx);
                }
            }))
    }

    /// Renders the window's shared toolbar bar, zoom popover, and anchored menu
    /// layer directly against this `Viewer`'s own `Context<Viewer>` (R17.1).
    pub(super) fn render_shared_toolbar(
        &mut self,
        toolbar_width: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (
        gpui::AnyElement,
        Option<gpui::AnyElement>,
        Option<gpui::AnyElement>,
    ) {
        if self.controls.take_menu_stale() {
            self.commit_inline_editors(window, cx);
            self.close_menu(window, cx);
        }
        self.sync_inline_editors(window, cx);
        #[cfg(test)]
        {
            self.drawn_place = Default::default();
        }
        if self.scan_open() && self.shared().is_some() {
            let bar = self.scan_toolbar_element(toolbar_width, window, cx);
            let menu = self.controls.menu_layer(window, cx);
            return (bar, None, menu);
        }
        self.fit_before_toolbar(window, cx);
        #[cfg(test)]
        {
            self.drawn_place = (
                format!("{} page {}", self.zoom_label(), self.page),
                self.viewport,
            );
        }
        let bar = self.header(toolbar_width, window, cx);
        let zoom_popover = self.zoom_popover_layer(window, cx);
        let menu = self.controls.menu_layer(window, cx);
        (bar, zoom_popover, menu)
    }

    /// Whether the shared toolbar has fixed height and no open deferred overlay,
    /// so `WorkspaceWindow` can cache it across inactive-pane notifications.
    pub(crate) fn toolbar_cacheable(&self, cx: &gpui::App) -> bool {
        !self.scan_open()
            && !self.controls.menu_open(cx)
            && self.controls.zoom_popover_field().is_none()
            && !self.tab.context.split_menu_open
    }

    pub(crate) fn button_bounds(&self, id: &str) -> Option<gpui::Bounds<gpui::Pixels>> {
        self.buttons
            .iter()
            .find(|(key, _)| *key == id)
            .map(|(_, rect)| *rect)
    }

    /// Commits active inline editors, applies a picture being placed and closes any open menu when
    /// leaving a pane or tab.
    pub(crate) fn leave_toolbar_transients(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_inline_editors(window, cx);
        if self.editor.picture_pending() {
            self.editor.picture_left = true;
        } else {
            self.finish_image(true, cx);
        }
        self.rail.cancel_drag();
        self.close_menu(window, cx);
    }

    /// The zoom and page the toolbar shows, the page area they are for, and the measured one.
    #[cfg(test)]
    pub(crate) fn drawn_place(&self) -> (String, (f64, f64), (f64, f64)) {
        let (place, area) = self.drawn_place.clone();
        (place, area, self.viewport)
    }

    #[cfg(test)]
    pub(crate) fn render_count(&self) -> usize {
        self.render_count.get()
    }

    #[cfg(test)]
    pub(crate) fn shared_changed_count(&self) -> usize {
        self.shared_changed_count.get()
    }

    #[cfg(test)]
    pub(crate) fn scan_progress_notify_count(&self) -> usize {
        self.scan_progress_notify_count.get()
    }

    /// Shows the open document as a DjVu file, which needs no engine here.
    #[cfg(test)]
    pub(crate) fn become_djvu_for_test(&mut self, cx: &mut Context<Self>) {
        let size = crate::engine::DjvuPageSize {
            width: 1200,
            height: 1600,
            dpi: 150,
            rotation: 0,
        };
        let (source, pages) = crate::viewport_djvu::Djvu::new(crate::engine::DjvuDocument {
            epoch: 1,
            page_count: 1,
            doc_type: "single".into(),
            pages: vec![Some(size)],
        })
        .unwrap();
        let document = self.document.as_mut().unwrap();
        // A reader that never answers, and never fails either.
        document.reader = reader::Reader::inert(document.grant.clone(), pages.clone());
        document.session = document.reader.subscribe().0;
        document.source = Source::Djvu(source);
        document.pages = pages;
        document.pages_generation += 1;
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn page_for_test(&self) -> usize {
        self.page
    }

    #[cfg(test)]
    pub(crate) fn scroll_for_test(&mut self, dy: f64, cx: &mut Context<Self>) {
        self.scroll_by(0., dy);
        cx.notify();
    }

    /// Zoom, the share of the top page above the view, the space above it, the gap the layout has
    /// there, the view's height, and that page.
    #[cfg(test)]
    pub(crate) fn split_anchor_for_test(&self) -> Anchor {
        self.live_anchor()
    }

    #[cfg(test)]
    pub(crate) fn assert_split_landing(&self, mut anchor: Anchor) {
        let geometry = self.geometry.as_ref().unwrap();
        let page = anchor.page;
        anchor.page = self.geometry_page(page);
        assert_eq!(self.page_of(anchor.page - 1), page);
        let expected = geometry.scroll_for_anchor(&anchor, None);
        assert!(
            (self.scroll.top - expected.top).abs() <= 1.0,
            "expected clamped top {expected:?} for {anchor:?}, got {:?}",
            self.scroll
        );
    }

    #[cfg(test)]
    pub(crate) fn place_for_test(&self) -> ([f64; 6], usize) {
        let geometry = self.geometry.as_ref().unwrap();
        let top = self.scroll.top;
        let index = geometry
            .page_rects
            .iter()
            .position(|rect| rect.bottom() > top)
            .unwrap();
        let rect = geometry.page_rects[index];
        let down = ((top - rect.top) / rect.height).max(0.0);
        let zoom = geometry.scale_for_page(index + 1, self.scale(self.viewport));
        let above = (rect.top - top).max(0.0);
        let gap = if index == 0 {
            geometry.inset_top
        } else {
            geometry.row_gap.unwrap()
        };
        let below = geometry.vertical_range().max - top;
        (
            [zoom, down, above, gap, self.viewport.1, below],
            self.page_of(index),
        )
    }

    /// The share of `page` left of the middle of the view.
    #[cfg(test)]
    pub(crate) fn middle_across_for_test(&self, page: usize) -> f64 {
        let rect = self.geometry.as_ref().unwrap().page_rects[page - 1];
        (self.scroll.left + self.viewport.0 / 2.0 - rect.left) / rect.width
    }

    /// Lands on `page`, then scrolls by `offset`.
    #[cfg(test)]
    pub(crate) fn show_place_for_test(
        &mut self,
        continuous: bool,
        zoom: Zoom,
        page: usize,
        offset: f64,
        cx: &mut Context<Self>,
    ) {
        self.set_continuous(continuous);
        self.zoom_to(zoom, self.centre());
        self.jump(page);
        if offset != 0.0 {
            self.scroll_by(0.0, offset);
        }
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn zoom_scale_for_test(&self) -> f64 {
        self.scale(self.viewport)
    }

    #[cfg(test)]
    pub(crate) fn view_zoom_and_sidebar_for_test(&self) -> (Zoom, bool) {
        (self.zoom, self.sides.sidebar_open())
    }

    #[cfg(test)]
    pub(crate) fn button_bounds_for_test(&self, id: &str) -> Option<Bounds<Pixels>> {
        self.buttons
            .iter()
            .find(|(key, _)| *key == id)
            .map(|(_, rect)| *rect)
    }

    #[cfg(test)]
    pub(crate) fn open_page_editor_and_type_for_test(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use gpui::EntityInputHandler as _;
        self.open_page_editor(window, cx);
        if let Some(field) = self.controls.page_editor_field().cloned() {
            field.update(cx, |f, cx| {
                f.replace_text_in_range(None, text, window, cx);
            });
        }
    }

    #[cfg(test)]
    pub(crate) fn page_editor_open_for_test(&self) -> bool {
        self.controls.page_editor_field().is_some()
    }

    #[cfg(test)]
    pub(crate) fn open_zoom_popover_and_type_for_test(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use gpui::EntityInputHandler as _;
        self.open_zoom_popover(window, cx);
        if let Some(field) = self.controls.zoom_popover_field().cloned() {
            field.update(cx, |f, cx| {
                f.replace_text_in_range(None, text, window, cx);
            });
        }
    }

    #[cfg(test)]
    pub(crate) fn zoom_popover_open_for_test(&self) -> bool {
        self.controls.zoom_popover_field().is_some()
    }

    #[cfg(test)]
    pub(crate) fn scan_open_for_test(&self) -> bool {
        self.scan_open()
    }

    #[cfg(test)]
    pub(crate) fn mount_selectable_text_for_test(&mut self, cx: &mut Context<Self>) {
        if let Some(doc) = &mut self.document {
            let place = doc.text.placement(1);
            doc.text = crate::selection::tests::linked_page(serde_json::json!([]));
            if let Some(place) = place {
                doc.text.place(std::iter::once(place));
            }
            doc.text.select_all();
            cx.notify();
        }
    }

    #[cfg(test)]
    pub(crate) fn selected_text_for_test(&self) -> String {
        self.document
            .as_ref()
            .map(|doc| doc.text.copy_text())
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn equalize_widths_for_test(&self) -> bool {
        self.equalize_widths
    }

    #[cfg(test)]
    pub(crate) fn live_edits_count_for_test(&self) -> usize {
        self.document
            .as_ref()
            .and_then(|doc| doc.edits.as_ref())
            .map_or(0, |edits| edits.live().count())
    }

    #[cfg(test)]
    pub(crate) fn ledger_used_for_test(&self) -> u64 {
        self.ledger.used()
    }

    #[cfg(test)]
    pub(crate) fn tile_count_for_test(&self) -> usize {
        self.document.as_ref().map_or(0, |doc| doc.tiles.len())
    }

    #[cfg(test)]
    pub(crate) fn reader_release_count_for_test(&self) -> usize {
        self.document
            .as_ref()
            .map_or(0, |doc| doc.reader.release_count())
    }

    /// Whether this view has something whole that can stay while another tab loads.
    pub(crate) fn shows_something_whole(&self) -> bool {
        self.last_complete_frame.is_some() || self.tab_ready()
    }

    /// Whether this view shows something whole that can stay while a new file loads. Scan Cleanup
    /// draws its own pages and gives up the reader's frame.
    pub(crate) fn has_last_complete_frame(&self) -> bool {
        self.scan_open() || self.last_complete_frame.is_some()
    }

    #[cfg(test)]
    pub(crate) fn trigger_page_turn_hold_for_test(&mut self, page: usize) {
        self.hold_for_jump(page);
    }

    #[cfg(test)]
    pub(crate) fn has_page_turn_hold_for_test(&self) -> bool {
        self.page_turn_hold.is_some()
    }

    #[cfg(test)]
    pub(crate) fn is_cold_for_test(&self) -> bool {
        self.document.is_none()
    }

    #[cfg(test)]
    pub(crate) fn current_page_reveal_complete_for_test(&self) -> bool {
        let Some(doc) = &self.document else {
            return false;
        };
        let visible = doc.tiles.viewport_plan();
        if visible.is_empty() || !doc.tiles.viewport_ready() {
            return false;
        }
        let mut pages = Vec::new();
        for key in visible {
            if !pages.contains(&key.page) {
                pages.push(key.page);
            }
        }
        pages.into_iter().all(|page| {
            let keys: Vec<tiles::TileKey> =
                visible.iter().filter(|k| k.page == page).cloned().collect();
            matches!(
                doc.tiles.reveal_page(&keys[0], &keys),
                tiles::PageReveal::Complete(_)
            )
        })
    }

    #[cfg(test)]
    pub(crate) fn seed_memory_test_tiles_for_test(
        &mut self,
        extra_pages: &[u32],
        preview_bytes: usize,
        cx: &mut Context<Self>,
    ) {
        self.upload_planned_tiles_for_test(cx);
        let ledger = &mut self.ledger;
        let doc = self.document.as_mut().expect("document");
        let visible: Vec<TileKey> = doc.tiles.viewport_plan().to_vec();
        for key in &visible {
            doc.tiles.painted(key, ledger);
        }
        let extra: Vec<(TileKey, Arc<RenderImage>)> = extra_pages
            .iter()
            .map(|&page| {
                let image = page_picture(image::RgbaImage::from_pixel(
                    4,
                    4,
                    image::Rgba([240, 240, 240, 255]),
                ))
                .unwrap();
                (
                    TileKey {
                        document: doc.id,
                        revision: doc.revision.clone(),
                        exact_placement: false,
                        appearance: doc.appearance,
                        page,
                        rotation: 0,
                        scale: 1.0f64.to_bits(),
                        raster: (512, 512),
                        rect: [0, 0, 512, 512],
                    },
                    image,
                )
            })
            .collect();
        let extra_keys: Vec<TileKey> = extra.iter().map(|(k, _)| k.clone()).collect();
        doc.tiles.seed_stand_ins(extra, doc.id, ledger);
        for key in &extra_keys {
            doc.tiles.painted(key, ledger);
        }
        if preview_bytes > 0 {
            doc.preview_cached_jpegs
                .insert(1, Arc::from(vec![0xABu8; preview_bytes]));
            doc.preview_cached_jpeg_bytes = preview_bytes;
        }
        self.rested = doc.tiles.viewport_ready();
    }

    #[cfg(test)]
    pub(crate) fn ahead_count_for_test(&self) -> usize {
        self.ahead.len()
    }

    /// Queues and completes pending visible page tiles through the real
    /// `Tiles::next_request` -> `Viewer::reply` pipeline so tests can prove an
    /// inactive `.cached()` pane repaints on finished page renders.
    #[cfg(test)]
    pub(crate) fn deliver_pending_tiles_for_test(&mut self, cx: &mut Context<Self>) -> usize {
        let mut delivered = 0;
        loop {
            let next_id = self.tile_request_id.wrapping_add(1);
            let Some(doc_id) = self.document.as_mut().and_then(|doc| {
                doc.tiles.next_request(next_id, &self.ledger)?;
                Some(doc.id)
            }) else {
                break;
            };
            self.tile_request_id = next_id;
            let tile = crate::engine::Tile {
                generation: next_id,
                width: 4,
                height: 4,
                pixels: vec![0xff; 4 * 4 * 4],
                reused: false,
                fonts: None,
            };
            self.reply(
                doc_id,
                reader::RequestKind::Tile,
                None,
                Ok(Reply::Tile(tile)),
                None,
                cx,
            );
            delivered += 1;
        }
        delivered
    }
    /// Collect all notices this viewer wants in the window's toast stack (W15).
    pub(crate) fn collect_toasts(
        &self,
        tab_id: &str,
        viewer: &gpui::Entity<Viewer>,
        cx: &gpui::App,
    ) -> Vec<crate::ui::ToastItem> {
        let mut items = self.notice_toasts(tab_id, viewer, cx);
        if let Some(combine) = self.combine_toast(tab_id, viewer, cx) {
            items.push(combine);
        }
        if let Some(scan) = self.scan_toast(tab_id, viewer, cx) {
            items.push(scan);
        }
        if let Some(export) = self.export_toast(tab_id, viewer, cx) {
            items.push(export);
        }
        items.extend(self.insert_toast(tab_id, viewer, cx));
        items.extend(self.optimize_toast(tab_id, viewer, cx));
        if let Some(equalize) = self.equalize_toast(tab_id, viewer, cx) {
            items.push(equalize);
        }
        if let Some(print_warning) = self.print_warning_toast(tab_id, viewer) {
            items.push(print_warning);
        }
        if let Some(review) = self.review_toast(tab_id, viewer, cx) {
            items.push(review);
        }
        if let Some(bookmark) = self.bookmark_toast(tab_id, viewer, cx) {
            items.push(bookmark);
        }
        items
    }

    /// Another frame is needed to drain retired tiles or log a rest.
    fn busy(&self) -> bool {
        !self.closing.is_empty()
            || self.document.as_ref().is_some_and(|document| {
                document.tiles.draining() > 0
                    || document.tiles.needs_plan()
                    || (self.released && document.tiles.missing() > 0)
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

    fn sheet(width: f64, height: f64) -> PageBox {
        PageBox {
            view_box: [0., 0., width, height],
            rotation: 0,
            user_unit: 1.,
        }
    }

    fn set_pages(viewer: &mut Viewer, pages: Vec<PageBox>) {
        let doc = viewer.document.as_mut().unwrap();
        doc.pages = pages;
        doc.pages_generation = doc.pages_generation.wrapping_add(1);
    }

    /// The book becomes its first page `count` times.
    fn repeat_page(viewer: &mut Viewer, count: usize) {
        let page = viewer.document.as_ref().unwrap().pages[0];
        set_pages(viewer, vec![page; count]);
    }

    fn tiles_of(viewer: &Viewer) -> &tiles::Tiles<Arc<RenderImage>> {
        &viewer.document.as_ref().unwrap().tiles
    }

    /// Closes the document's tiles and paints the two frames after which their memory is free.
    fn close_tiles(viewer: &mut Viewer) {
        let doc = viewer.document.as_mut().unwrap();
        doc.tiles.close(&mut viewer.ledger);
        doc.tiles.frame_painted(&mut viewer.ledger);
        doc.tiles.frame_painted(&mut viewer.ledger);
    }

    /// The tiles whose pictures the frame shows.
    fn keys_of(frame: &Frame) -> Vec<TileKey> {
        frame
            .images
            .iter()
            .filter_map(|(_, _, key)| key.clone())
            .collect()
    }

    fn ahead_on(viewer: &Viewer, page: u32) -> Vec<TileKey> {
        viewer
            .ahead
            .iter()
            .filter(|key| key.page == page)
            .cloned()
            .collect()
    }

    fn flat_picture(width: u32, height: u32, color: image::Rgba<u8>) -> Arc<RenderImage> {
        page_picture(image::RgbaImage::from_pixel(width, height, color)).unwrap()
    }

    fn failed(generation: u64, code: &str, message: &str) -> Result<Reply, Error> {
        Ok(Reply::Failed {
            generation: Some(generation),
            error: Error::new(code, message),
        })
    }

    /// The engine's answer reaches the viewer.
    fn answer(
        viewer: &mut Viewer,
        document: u64,
        kind: reader::RequestKind,
        reply: Result<Reply, Error>,
        cx: &mut Context<Viewer>,
    ) {
        viewer.reply(document, kind, None, reply, None, cx);
    }

    #[gpui::test]
    fn undo_shortcut_keeps_reader_focus_without_framing_the_pages(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = tab::tests::editable_tab("reader-frame", cx);
        let area = cx.read(|cx| view.read(cx).page_hitbox.as_ref().unwrap().bounds);
        cx.simulate_click(area.center(), gpui::Modifiers::none());
        cx.simulate_keystrokes("secondary-z");
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert!(view.read(cx).focus.is_focused(window));
            assert!(window.last_input_was_keyboard());
            let pages = area.scale(window.scale_factor());
            let theme = Theme::new(cx.global::<Settings>().active.dark);
            // GPUI paints a square border as solid strips clipped to the edges.
            assert!(
                !window.painted_quads().iter().any(|quad| {
                    quad.bounds == pages && quad.background == gpui::solid_background(theme.primary)
                }),
                "the shortcut painted a border around the reading area"
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }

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

    #[gpui::test]
    fn restarting_with_a_pending_text_read_allows_the_next_page(cx: &mut gpui::TestAppContext) {
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let doc = viewer.document.as_mut().unwrap();
            let id = doc.id;
            doc.text = Layer::default();
            doc.text
                .place((1..=2).map(|number| crate::selection::layer::Placement {
                    number,
                    matrix: [1., 0., 0., -1., 0., 792.],
                    bounds: Bounds::new(point(px(0.), px(0.)), size(px(612.), px(792.))),
                    view: [0., 0., 612., 792.],
                }));
            assert!(doc.text.request(41, 1).is_some());
            answer(
                viewer,
                id,
                reader::RequestKind::Text,
                Err(Error::new("exited", "engine stopped")),
                cx,
            );
            let text = &mut viewer.document.as_mut().unwrap().text;
            assert!(text.request(42, 2).is_some());
        });
    }

    #[gpui::test]
    fn cancelled_text_can_be_read_again_only_while_wanted(cx: &mut gpui::TestAppContext) {
        use crate::selection::layer::{Placement, TextStatus};
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let doc = viewer.document.as_mut().unwrap();
            let id = doc.id;
            doc.text = Layer::default();
            doc.text.place(std::iter::once(Placement {
                number: 1,
                matrix: [1., 0., 0., -1., 0., 792.],
                bounds: Bounds::new(point(px(0.), px(0.)), size(px(612.), px(792.))),
                view: [0., 0., 612., 792.],
            }));
            let query = doc.text.request(41, 1).unwrap();
            answer(
                viewer,
                id,
                reader::RequestKind::Text,
                failed(41, "cancelled", "withdrawn"),
                cx,
            );
            let text = &mut viewer.document.as_mut().unwrap().text;
            assert_eq!(text.status(1), TextStatus::Pending);
            assert_eq!(text.request(42, 1), Some(query));
            text.place(std::iter::empty());
            answer(
                viewer,
                id,
                reader::RequestKind::Text,
                failed(42, "cancelled", "withdrawn"),
                cx,
            );
            assert!(
                viewer
                    .document
                    .as_mut()
                    .unwrap()
                    .text
                    .request(43, 1)
                    .is_none()
            );
        });
    }

    /// A failed text read whose generation collides with a pending thumbnail
    /// releases only the text read and never retires or refuses the thumbnail;
    /// conversely a cancelled tile frees only the tile slot and leaves the text
    /// read owed.
    #[gpui::test]
    fn failed_text_with_same_generation_as_pending_thumbnail_never_retires_thumbnail(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = tab::tests::editable_tab("colliding-text-and-thumb", cx);
        view.update(cx, |viewer, cx| {
            let doc = viewer.document.as_mut().unwrap();
            let doc_id = doc.id;
            let thumb = TileKey {
                document: doc_id,
                revision: doc.revision.clone(),
                exact_placement: false,
                appearance: 0,
                page: 2,
                rotation: 0,
                scale: 0.25f64.to_bits(),
                raster: (64, 64),
                rect: [0, 0, 64, 64],
            };
            doc.tiles.close(&mut viewer.ledger);
            doc.tiles.frame_painted(&mut viewer.ledger);
            doc.tiles.frame_painted(&mut viewer.ledger);
            doc.tiles.plan_with_rail(
                vec![],
                vec![thumb.clone()],
                vec![],
                vec![],
                &mut viewer.ledger,
            );
            assert_eq!(
                doc.tiles.next_rail_request(5, &viewer.ledger),
                Some(thumb.clone())
            );
            doc.text.place(std::iter::once(Placement {
                number: 1,
                matrix: [1., 0., 0., -1., 0., 792.],
                bounds: Bounds::new(point(px(0.), px(0.)), size(px(612.), px(792.))),
                view: [0., 0., 612., 792.],
            }));
            assert!(doc.text.request(5, 1).is_some(), "text read is owed");

            // The text read overtakes the queued thumbnail and fails with the
            // same generation number 5.
            answer(
                viewer,
                doc_id,
                reader::RequestKind::Text,
                failed(5, "unsupported", "no text"),
                cx,
            );
            let doc = viewer.document.as_mut().unwrap();
            assert!(
                !doc.text.reading(),
                "failed text read must release its owed slot"
            );
            assert_eq!(
                doc.tiles.pending(5),
                Some(&thumb),
                "pending thumbnail with colliding generation must stay tracked"
            );
            assert!(
                !doc.tiles.refused(&thumb),
                "text failure must never refuse the colliding thumbnail"
            );

            // Conversely, a cancelled tile with the same generation as an owed
            // text read frees only the tile slot and leaves the text read owed.
            let visible = TileKey {
                page: 1,
                scale: 1.0f64.to_bits(),
                ..thumb.clone()
            };
            doc.tiles.plan_with_rail(
                vec![visible.clone()],
                vec![],
                vec![],
                vec![],
                &mut viewer.ledger,
            );
            assert_eq!(
                doc.tiles.next_visible_request(7, &viewer.ledger),
                Some(visible.clone())
            );
            doc.text = Layer::default();
            doc.text.place(std::iter::once(Placement {
                number: 1,
                matrix: [1., 0., 0., -1., 0., 792.],
                bounds: Bounds::new(point(px(0.), px(0.)), size(px(612.), px(792.))),
                view: [0., 0., 612., 792.],
            }));
            assert!(doc.text.request(7, 1).is_some());
            answer(
                viewer,
                doc_id,
                reader::RequestKind::Tile,
                failed(7, "cancelled", "moved"),
                cx,
            );
            let doc = viewer.document.as_ref().unwrap();
            assert_eq!(doc.tiles.in_flight_len(), 0, "cancelled tile slot freed");
            assert!(
                doc.text.reading() && doc.text.awaits(7),
                "tile cancellation must leave the colliding text read owed"
            );
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn discrete_wheel_zoom_renders_immediately_and_pixel_zoom_coalesces_briefly() {
        assert_eq!(
            wheel_zoom_grace(gpui::ScrollDelta::Lines(point(0.0, 1.0))),
            Duration::ZERO
        );
        assert_eq!(
            wheel_zoom_grace(gpui::ScrollDelta::Pixels(point(px(0.0), px(100.0)))),
            ZOOM_GRACE
        );
        assert!(ZOOM_GRACE >= Duration::from_millis(24));
        assert!(ZOOM_GRACE < Duration::from_millis(100));
    }
    #[test]
    fn rotate_render_image_preserves_bgra_and_moves_top_left_clockwise() {
        // 2x3 BGRA image with marker pixel at (0, 0) = [10, 20, 30, 255].
        let mut img = image::RgbaImage::from_pixel(2, 3, image::Rgba([0, 0, 0, 255]));
        img.put_pixel(0, 0, image::Rgba([10, 20, 30, 255]));
        let render = RenderImage::new([image::Frame::new(img)]);

        // 90° CW -> 3x2, marker moves to top-right (2, 0).
        let r90 = rotate_render_image(&render, 90).unwrap();
        assert_eq!((r90.size(0).width.0, r90.size(0).height.0), (3, 2));
        let b90 = r90.as_bytes(0).unwrap();
        assert_eq!(&b90[2 * 4..3 * 4], &[10, 20, 30, 255]);

        // 180° -> 2x3, marker moves to bottom-right (1, 2).
        let r180 = rotate_render_image(&render, 180).unwrap();
        assert_eq!((r180.size(0).width.0, r180.size(0).height.0), (2, 3));
        let b180 = r180.as_bytes(0).unwrap();
        assert_eq!(&b180[(2 * 2 + 1) * 4..(2 * 2 + 2) * 4], &[10, 20, 30, 255]);

        // 270° CW -> 3x2, marker moves to bottom-left (0, 1).
        let r270 = rotate_render_image(&render, 270).unwrap();
        assert_eq!((r270.size(0).width.0, r270.size(0).height.0), (3, 2));
        let b270 = r270.as_bytes(0).unwrap();
        assert_eq!(&b270[3 * 4..4 * 4], &[10, 20, 30, 255]);
    }

    #[gpui::test]
    fn fit_height_reveals_a_destination_on_a_strip_at_minimum_scale(cx: &mut gpui::TestAppContext) {
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let doc = viewer.document.as_mut().unwrap();
            doc.pages[1].view_box[3] = 40000.;
            doc.pages_generation += 1;
            viewer.continuous = true;
            viewer.zoom = Zoom::FitHeight;
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(900.), px(600.)));
            viewer.prepare(bounds, 1., false, cx);
            viewer.jump_to_page_fraction(2, 0.93, cx);
            viewer.prepare(bounds, 1., false, cx);
            let g = viewer.geometry.as_ref().unwrap();
            let rect = g.page_rects[1];
            let y = rect.top + 0.93 * rect.height - g.physical_scroll_origin - viewer.scroll.top;
            assert!(rect.height > viewer.viewport.1);
            assert!((0.0..viewer.viewport.1).contains(&y), "{y}");
        });
    }

    #[gpui::test]
    fn visible_matches_on_either_leaf_leave_both_axes_still(cx: &mut gpui::TestAppContext) {
        tab::tests::with_reader(cx, |viewer, window, cx| {
            viewer.toggle_sidebar(window, cx);
            viewer.run_search("", cx);
            viewer.continuous = true;
            viewer.view_mode = layout::ViewMode::Facing;
            viewer.zoom = Zoom::FitHeight;
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(700.), px(800.)));
            viewer.prepare(bounds, 1., false, cx);
            viewer.jump(1);
            viewer.scroll_by(180., 0.);
            viewer.prepare(bounds, 1., false, cx);
            let before = viewer.scroll;
            for page in [2, 1] {
                let sheet = viewer.geometry.as_ref().unwrap().page_rects[page - 1];
                let x = sheet.left + if page == 1 { sheet.width - 50. } else { 30. } - before.left;
                assert!((0.0..viewer.viewport.0 - 10.).contains(&x));
                let hit = find::tests::hit(page as u32, 0, 0, "A");
                viewer.found_mut().unwrap().results.push(hit);
                viewer.select_match(2 - page, cx);
                viewer.reveal_hit(page, (0.5, [x, 395., x + 10., 405.]));
                assert_eq!(viewer.scroll, before);
                assert_eq!(viewer.page, page);
            }
            viewer.continuous = false;
            viewer.zoom = Zoom::Manual(3.);
            viewer.jump(1);
            viewer.prepare(bounds, 1., false, cx);
            let right = viewer.geometry.as_ref().unwrap().page_rects[1];
            assert!(right.left >= viewer.scroll.left + viewer.viewport.0);
            viewer.select_match(0, cx);
            viewer.prepare(bounds, 1., false, cx);
            assert_eq!(viewer.page, 2);
            assert!(right.left < viewer.scroll.left + viewer.viewport.0);
            let text = &viewer.document.as_ref().unwrap().text;
            assert!(text.placement(2).is_some());
        });
    }

    #[gpui::test]
    fn fit_height_centres_whole_pages_but_leaves_hand_scrolling_free(
        cx: &mut gpui::TestAppContext,
    ) {
        tab::tests::with_reader(cx, |viewer, _, cx| {
            repeat_page(viewer, 316);
            viewer.continuous = true;
            viewer.view_mode = layout::ViewMode::Single;
            for scale in [1., 1.5, 2.] {
                for height in [601., 764., 913.] {
                    let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1100.), px(height)));
                    viewer.prepare(bounds, scale, false, cx);
                    viewer.zoom_to(Zoom::Manual(2.), viewer.centre());
                    viewer.jump(152);
                    viewer.scroll_by(0., 103.);
                    viewer.zoom_to(Zoom::FitHeight, viewer.centre());
                    for (step, page) in [152, 153, 152, 201].into_iter().enumerate() {
                        viewer.prepare(bounds, scale, false, cx);
                        assert_eq!(viewer.page, page);
                        let g = viewer.geometry.as_ref().unwrap();
                        let top = viewer.scroll.top + g.physical_scroll_origin;
                        let bottom = top + viewer.viewport.1;
                        let rect = g.page_rects[page - 1];
                        assert!(((rect.top - top) - (bottom - rect.bottom())).abs() < 0.001);
                        assert!(g.page_rects[page - 2].bottom() <= top + 0.001);
                        assert!(g.page_rects[page].top >= bottom - 0.001);
                        match step {
                            2 => viewer.jump_to_page_fraction(201, 0.6, cx),
                            0 => viewer.turn(true),
                            1 => viewer.turn(false),
                            _ => {}
                        }
                    }
                    let start = viewer.scroll.top;
                    viewer.scroll_by(0., 73.);
                    viewer.prepare(bounds, scale, false, cx);
                    assert!((viewer.scroll.top - start - 73.).abs() < 0.001);
                }
            }
        });
    }

    #[gpui::test]
    fn a_facing_jump_keeps_its_page_until_scroll(cx: &mut gpui::TestAppContext) {
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1440.), px(400.)));
            for continuous in [true, false] {
                for (mode, page) in [
                    (layout::ViewMode::Single, 2),
                    (layout::ViewMode::Facing, 2),
                    (layout::ViewMode::FacingFirstSingle, 3),
                ] {
                    viewer.continuous = continuous;
                    viewer.view_mode = mode;
                    viewer.zoom = Zoom::Manual(1.);
                    viewer.prepare(bounds, 1., false, cx);
                    viewer.jump(1);
                    viewer.jump_to_page_fraction(page, 0.25, cx);
                    viewer.prepare(bounds, 1., false, cx);
                    assert_eq!(viewer.page, page, "{mode:?}, continuous={continuous}");
                }
            }
            viewer.continuous = true;
            viewer.view_mode = layout::ViewMode::Facing;
            viewer.zoom = Zoom::Manual(1.);
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1440.), px(400.)));
            viewer.prepare(bounds, 1., false, cx);
            viewer.jump(2);
            viewer.prepare(bounds, 1., false, cx);
            assert_eq!(viewer.page, 2);
            viewer.scroll_by(0., 80.);
            viewer.prepare(bounds, 1., false, cx);
            assert_eq!(viewer.page, 1, "scrolling restores the partial-tie rule");
            viewer.scroll_by(0., -80.);
            viewer.prepare(bounds, 1., false, cx);
            assert_eq!(viewer.page, 1, "scrolling back must not replay the jump");
        });
    }

    #[gpui::test]
    fn a_jump_to_the_last_page_survives_a_resize_that_fits_the_book(cx: &mut gpui::TestAppContext) {
        for (focus, expected) in [(Some(560.), 3), (Some(340.), 2), (None, 3)] {
            tab::tests::with_reader(cx, |viewer, _, cx| {
                set_pages(viewer, vec![sheet(600., 200.); 3]);
                viewer.zoom = Zoom::Manual(1.);
                viewer.continuous = true;
                viewer.view_mode = layout::ViewMode::Single;
                let bounds =
                    |height| Bounds::new(point(px(0.), px(0.)), size(px(800.), px(height)));
                viewer.prepare(bounds(400.), 1., false, cx);
                viewer.jump(3);
                viewer.prepare(bounds(400.), 1., false, cx);
                assert!(viewer.scroll.top > 0.);
                viewer.prepare(bounds(900.), 1., false, cx);
                assert_eq!(viewer.scroll.top, 0.);
                assert_eq!(viewer.page, 3);
                if let Some(y) = focus {
                    viewer.zoom_to(Zoom::Manual(8.), (400., y));
                    // The toolbar reads before the page surface prepares this frame.
                    assert_eq!(viewer.pending_toolbar_page(), expected);
                } else {
                    viewer.set_continuous(false);
                    viewer.prepare(bounds(900.), 1., false, cx);
                    viewer.set_continuous(true);
                }
                viewer.prepare(bounds(900.), 1., false, cx);
                assert_eq!(viewer.page, expected);
            });
        }
    }

    /// L03: growing a viewport near the end of a document clamps scroll, and
    /// shrinking back within the same resize burst must return to the committed
    /// reading point rather than keeping the intermediate clamp.
    #[gpui::test]
    fn resize_burst_near_document_end_returns_to_committed_reading_point(
        cx: &mut gpui::TestAppContext,
    ) {
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let page = sheet(612.0, 792.0);
            set_pages(viewer, vec![page; 10]);
            viewer.zoom = Zoom::Manual(1.0);
            viewer.continuous = true;
            viewer.view_mode = layout::ViewMode::Single;

            let initial_bounds = Bounds::new(point(px(0.), px(0.)), size(px(800.), px(800.)));
            viewer.prepare(initial_bounds, 1.0, false, cx);
            viewer.jump(9);
            viewer.scroll_by(0.0, 250.0);
            viewer.prepare(initial_bounds, 1.0, false, cx);
            let committed_scroll = viewer.scroll;

            // Grow the viewport so scroll.top is clamped at the document end.
            let tall_bounds = Bounds::new(point(px(0.), px(0.)), size(px(800.), px(1500.)));
            viewer.prepare(tall_bounds, 1.0, false, cx);
            assert!(
                viewer.scroll.top < committed_scroll.top - 50.0,
                "tall viewport should clamp scroll.top near the end (was {}, now {})",
                committed_scroll.top,
                viewer.scroll.top
            );

            // Shrink back within the same burst: committed reading point must return.
            viewer.prepare(initial_bounds, 1.0, false, cx);
            assert!(
                (viewer.scroll.top - committed_scroll.top).abs() < 1.0,
                "expected return to committed scroll {}, got {}",
                committed_scroll.top,
                viewer.scroll.top
            );

            // A subsequent user scroll commits a new reading point.
            viewer.scroll_by(0.0, -400.0);
            viewer.prepare(initial_bounds, 1.0, false, cx);
            let moved_scroll = viewer.scroll;
            assert!(viewer.resize_anchor.is_none());
            viewer.prepare(tall_bounds, 1.0, false, cx);
            viewer.prepare(initial_bounds, 1.0, false, cx);
            assert!(
                (viewer.scroll.top - moved_scroll.top).abs() < 1.0,
                "expected new committed scroll {}, got {}",
                moved_scroll.top,
                viewer.scroll.top
            );
        });
    }

    /// L06 + W25: `defaultViewMode` and `equalizePageWidths` load from Settings,
    /// equalize mixed page widths around the lower median, and update live.
    #[gpui::test]
    fn default_view_mode_and_equalize_widths_load_from_settings_and_scale_mixed_pages(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::shell::settings::{PreferenceEdit, ViewMode as PrefViewMode};
        tab::tests::with_reader(cx, |viewer, _, cx| {
            Settings::set_preference(
                PreferenceEdit::DefaultViewMode(PrefViewMode::FacingFirstSingle),
                cx,
            );
            Settings::set_preference(PreferenceEdit::EqualizePageWidths(true), cx);
            viewer.defaults(cx);
            assert_eq!(viewer.view_mode, layout::ViewMode::FacingFirstSingle);
            assert!(viewer.equalize_widths);

            let narrow = sheet(600.0, 800.0);
            let wide = sheet(1200.0, 1600.0);
            set_pages(viewer, vec![narrow, wide, narrow]);
            viewer.view_mode = layout::ViewMode::Single;
            viewer.continuous = true;
            viewer.zoom = Zoom::Manual(1.0);

            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1400.), px(2000.)));
            viewer.prepare(bounds, 1.0, false, cx);
            let geometry = viewer.geometry.clone().unwrap();
            let placed = viewer.place_at(&geometry, viewer.scroll, 1.0);
            let p1 = placed.iter().find(|p| p.page == 1).unwrap();
            let p2 = placed.iter().find(|p| p.page == 2).unwrap();
            assert_eq!(p1.raster.0, 600);
            assert_eq!(
                p2.raster.0, 600,
                "wide page should equalize to median width 600"
            );
            assert!((p2.scale - 0.5).abs() < 1e-6);

            // Disabling equalization live restores natural 1200 px width.
            viewer.set_equalize_widths(false);
            viewer.prepare(bounds, 1.0, false, cx);
            let geometry = viewer.geometry.clone().unwrap();
            let placed = viewer.place_at(&geometry, viewer.scroll, 1.0);
            let p2_raw = placed.iter().find(|p| p.page == 2).unwrap();
            assert_eq!(p2_raw.raster.0, 1200);
            assert!((p2_raw.scale - 1.0).abs() < 1e-6);
        });
    }

    #[gpui::test]
    fn continuous_fit_height_fits_each_row_independently_and_never_teleports_on_2280_mixed_pages(
        cx: &mut gpui::TestAppContext,
    ) {
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let normal = sheet(462.0, 650.0);
            let wide = sheet(4094.0, 650.0);
            let tall = sheet(462.0, 1200.0);
            let mut pages = vec![normal; 2280];
            pages[499] = wide;
            pages[1199] = wide;
            pages[2275] = tall; // page 2276
            set_pages(viewer, pages);
            viewer.view_mode = layout::ViewMode::Single;
            viewer.continuous = true;
            viewer.equalize_widths = false;
            viewer.zoom = Zoom::FitHeight;

            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1432.), px(790.)));
            viewer.prepare(bounds, 1.0, false, cx);
            viewer.jump(2275);
            viewer.prepare(bounds, 1.0, false, cx);

            let geom_before = viewer.geometry.clone().unwrap();
            // Available height = 790 - 40 = 750 px. Both 650 pt page 2275 and
            // 1200 pt page 2276 must fit 750 px independently (Stable c83d153aeb).
            assert!(
                (geom_before.page_rects[2274].height - 750.0).abs() < 1.0,
                "page 2275 height should fit 750 px, got {}",
                geom_before.page_rects[2274].height
            );
            assert!(
                (geom_before.page_rects[2275].height - 750.0).abs() < 1.0,
                "tall page 2276 must also fit 750 px in continuous Fit Height, got {}",
                geom_before.page_rects[2275].height
            );

            // Scroll smoothly onto page 2276: page indicator advances to 2276
            // without rebuilding layout or teleporting scroll.top.
            let scroll_before = viewer.scroll.top;
            viewer.scroll_by(0.0, 600.0);
            let scrolled_target = viewer.scroll.top;
            assert!((scrolled_target - (scroll_before + 600.0)).abs() < 1.0);
            viewer.prepare(bounds, 1.0, false, cx);
            assert_eq!(viewer.page, 2276);
            viewer.prepare(bounds, 1.0, false, cx);
            assert!(
                (viewer.scroll.top - scrolled_target).abs() < 1.0,
                "scrolling onto a taller page in continuous Fit Height must not teleport scroll (expected {scrolled_target}, got {})",
                viewer.scroll.top
            );
            let geom_after = viewer.geometry.clone().unwrap();
            assert!(
                Arc::ptr_eq(&geom_before, &geom_after),
                "continuous Fit Height must reuse Arc<Geometry> across page boundaries"
            );

            // Placed tiles use each page's own row scale.
            let placed = viewer.place_at(&geom_after, viewer.scroll, 1.0);
            let p2275 = placed.iter().find(|p| p.page == 2275).unwrap();
            let p2276 = placed.iter().find(|p| p.page == 2276).unwrap();
            assert!((p2275.scale - (750.0 / 650.0)).abs() < 1e-6);
            assert!((p2276.scale - (750.0 / 1200.0)).abs() < 1e-6);

            // Per-row continuous Fit Height remains active when equalizePageWidths is enabled (2267dd90d3).
            viewer.set_equalize_widths(true);
            viewer.prepare(bounds, 1.0, false, cx);
            let geom_eq = viewer.geometry.clone().unwrap();
            assert!((geom_eq.page_rects[2274].height - 750.0).abs() < 1.0);
            assert!((geom_eq.page_rects[2275].height - 750.0).abs() < 1.0);
        });
    }

    #[gpui::test]
    fn fit_width_ignores_extreme_outliers_and_preserves_centering_and_anchors_on_2280_pages(
        cx: &mut gpui::TestAppContext,
    ) {
        tab::tests::with_reader(cx, |viewer, window, cx| {
            let normal = sheet(462.0, 650.0);
            let wide = sheet(4094.0, 650.0);
            let tall = sheet(462.0, 1200.0);
            let mut pages = vec![normal; 2280];
            pages[499] = wide;
            pages[1199] = wide;
            pages[2275] = tall;
            set_pages(viewer, pages);
            viewer.view_mode = layout::ViewMode::Single;
            viewer.continuous = true;
            viewer.equalize_widths = false;

            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1432.), px(790.)));
            viewer.prepare(bounds, 1.0, false, cx);
            viewer.jump(2275);
            viewer.zoom_to(Zoom::Manual(1.15), viewer.centre());
            viewer.prepare(bounds, 1.0, false, cx);

            // Manual zoom 115%: neither Fit Width nor Fit Height may be highlighted.
            let focus_manual = viewer.focus_state(window, cx);
            assert!(!focus_manual.fit_width);
            assert!(!focus_manual.fit_height);
            assert!(!focus_manual.actual_size);
            assert_eq!(viewer.zoom_label(), "115%");

            // D48: Continuous Fit Width with equalize off ignores the 8.86x outliers
            // (4094 > 2 * 462) and fits the ordinary 462 pt pages (~301% instead of 34%),
            // invariant across ordinary pages (1, 2275) and the outlier page itself (500).
            viewer.zoom_to(Zoom::FitWidth, viewer.centre());
            viewer.prepare(bounds, 1.0, false, cx);
            let focus_fw = viewer.focus_state(window, cx);
            assert!(focus_fw.fit_width);
            assert!(!focus_fw.fit_height);
            let expected_ordinary_fw = (1432.0 - 40.0) / 462.0;
            assert!((viewer.scale(viewer.viewport) - expected_ordinary_fw).abs() < 1e-6);
            assert_eq!(viewer.zoom_label(), "301%");
            viewer.jump(1);
            viewer.prepare(bounds, 1.0, false, cx);
            assert!((viewer.scale(viewer.viewport) - expected_ordinary_fw).abs() < 1e-6);
            let centered_left = viewer.scroll.left;
            let geom = viewer.geometry.as_ref().unwrap();
            let p1_screen_left = geom.page_rects[0].left - centered_left;
            assert!(
                (p1_screen_left - (1432.0 - geom.page_rects[0].width) / 2.0).abs() <= 1.0,
                "ordinary page 1 must be centered on open, got left={p1_screen_left}"
            );

            // Vertical scrolling across ordinary pages must not drift sideways.
            viewer.scroll.top += 500.0;
            viewer.prepare(bounds, 1.0, false, cx);
            assert!((viewer.scroll.left - centered_left).abs() < 1e-6);

            // Outlier page 500 keeps the same scale, allows horizontal scroll, and
            // returning to ordinary pages re-centers automatically instead of stranding.
            viewer.jump(500);
            viewer.prepare(bounds, 1.0, false, cx);
            assert!((viewer.scale(viewer.viewport) - expected_ordinary_fw).abs() < 1e-6);
            let outlier_min_left = viewer
                .geometry
                .as_ref()
                .unwrap()
                .visible_horizontal_bounds(viewer.scroll.top, None);
            assert!(
                outlier_min_left.1 - outlier_min_left.0 > 1000.0,
                "outlier page 500 must be reachable by horizontal scroll"
            );
            viewer.scroll.left = outlier_min_left.1;
            viewer.prepare(bounds, 1.0, false, cx);
            assert!((viewer.scroll.left - outlier_min_left.1).abs() <= 1.0);
            viewer.jump(502);
            viewer.prepare(bounds, 1.0, false, cx);
            assert!(
                (viewer.scroll.left - centered_left).abs() <= 1.0,
                "returning to ordinary page must re-center instead of staying stranded"
            );

            // Resize, rotation, and re-applying Fit Width preserve page and anchor.
            let narrower = Bounds::new(point(px(0.), px(0.)), size(px(1100.), px(790.)));
            viewer.prepare(narrower, 1.0, false, cx);
            assert_eq!(viewer.page, 502);
            viewer.rotate(90);
            viewer.prepare(narrower, 1.0, false, cx);
            assert_eq!(viewer.page, 502);
            viewer.rotate(270);
            viewer.zoom_to(Zoom::FitWidth, viewer.centre());
            viewer.prepare(bounds, 1.0, false, cx);
            assert_eq!(viewer.page, 502);

            // With equalizePageWidths the 4094 pt outlier takes the common width too,
            // so every page still fills the view (301%).
            viewer.set_equalize_widths(true);
            viewer.prepare(bounds, 1.0, false, cx);
            let expected_eq_fw = expected_ordinary_fw;
            assert!((viewer.scale(viewer.viewport) - expected_eq_fw).abs() < 1e-6);
            assert_eq!(viewer.zoom_label(), "301%");
            viewer.jump(2275);
            viewer.prepare(bounds, 1.0, false, cx);
            assert!((viewer.scale(viewer.viewport) - expected_eq_fw).abs() < 1e-6);

            // Paged mode fits the current page's width directly even with equalization off.
            viewer.set_equalize_widths(false);
            viewer.set_continuous(false);
            viewer.prepare(bounds, 1.0, false, cx);
            assert!((viewer.scale(viewer.viewport) - (1432.0 - 40.0) / 462.0).abs() < 1e-6);
            viewer.jump(500);
            viewer.prepare(bounds, 1.0, false, cx);
            assert!((viewer.scale(viewer.viewport) - (1432.0 - 40.0) / 4094.0).abs() < 1e-6);

            // Fit Height highlights only Fit Height; manual zoom clears it.
            viewer.zoom_to(Zoom::FitHeight, viewer.centre());
            let focus_fh = viewer.focus_state(window, cx);
            assert!(!focus_fh.fit_width);
            assert!(focus_fh.fit_height);
            viewer.zoom_to(Zoom::Manual(1.15), viewer.centre());
            let focus_manual_again = viewer.focus_state(window, cx);
            assert!(!focus_manual_again.fit_width);
            assert!(!focus_manual_again.fit_height);

            // D48 same-shape outlier downscale: wrong-DPI scan (4956x7040, aspect within ±10%
            // of 559x788) scales to ordinary width in continuous Fit Width AND manual zoom,
            // while keeping real PDF page coordinates for annotations/selection placement.
            let book = sheet(559.0, 788.0);
            let wrong_dpi = sheet(4956.0, 7040.0);
            let mut book_pages = vec![book; 12];
            book_pages[4] = wrong_dpi; // page 5: 8.87x width, aspect ratio 1.0077 (same shape)
            set_pages(viewer, book_pages);
            viewer.set_continuous(true);
            viewer.set_equalize_widths(false);
            viewer.zoom_to(Zoom::FitWidth, viewer.centre());
            viewer.jump(5);
            viewer.prepare(bounds, 1.0, false, cx);
            let book_fw = (1432.0 - 40.0) / 559.0;
            assert!((viewer.scale(viewer.viewport) - book_fw).abs() < 1e-6);
            let geom_fw = viewer.geometry.as_ref().unwrap();
            assert!((geom_fw.page_rects[4].width - geom_fw.page_rects[0].width).abs() <= 1.0);

            // Stepping away from Fit Width to manual zoom keeps the downscale (no 9x jump).
            viewer.zoom_to(Zoom::Manual(2.0), viewer.centre());
            viewer.prepare(bounds, 1.0, false, cx);
            let geom_man = viewer.geometry.as_ref().unwrap();
            assert!((geom_man.page_rects[4].width - 559.0 * 2.0).abs() <= 1.0);

            // Selection/annotation coordinate mapping on the scaled outlier uses real PDF
            // coordinates [0..4956, 0..7040] in both directions (screen -> PDF and PDF -> screen).
            let doc = viewer.document.as_ref().unwrap();
            let placement = doc
                .text
                .placement(5)
                .expect("scaled outlier page 5 must have an active placement");
            assert_eq!(placement.view, [0.0, 0.0, 4956.0, 7040.0]);
            let center = placement.bounds.center();
            let (hit_page, hit_pdf) = doc
                .text
                .pdf_point(center)
                .expect("screen center on scaled outlier page must map to real PDF coords");
            assert_eq!(hit_page, 5);
            assert!(
                (hit_pdf[0] - 2478.0).abs() <= 5.0 && (hit_pdf[1] - 3520.0).abs() <= 5.0,
                "screen center must map to real PDF center (2478, 3520), got {hit_pdf:?}"
            );
            let draft =
                crate::pilot_edit::NoteDraft::sticky(4, wrong_dpi, [2478.0, 3520.0], "#ffd400")
                    .expect("valid sticky note in real PDF coordinates");
            let anchor = doc
                .note_anchor(&draft)
                .expect("note anchor on scaled outlier page");
            // `note_anchor` returns the top-right corner of the 20-pt sticky icon around
            // [2478, 3520].
            let half = (20.0 * (559.0 / 4956.0)) as f32;
            assert!(
                (f32::from(anchor.x) - (f32::from(center.x) + half)).abs() <= 1.5
                    && (f32::from(anchor.y) - (f32::from(center.y) - half)).abs() <= 1.5,
                "real PDF sticky note must stand around the scaled screen center, {half}px each way, got {anchor:?} vs {center:?}"
            );
        });
    }

    #[gpui::test]
    fn opening_frame_keeps_constant_scale_position_and_label_across_all_modes_and_saved_anchor(
        cx: &mut gpui::TestAppContext,
    ) {
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let narrow = sheet(559.0, 788.0);
            let wide = sheet(900.0, 788.0);
            let tall = sheet(559.0, 1100.0);
            // 100-page (> 64) mixed-width document: page 1 is narrow, later pages are wider/taller.
            let mut exact = vec![narrow; 100];
            exact[49] = wide;
            exact[79] = wide;
            exact[89] = tall;
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1432.), px(790.)));

            let reset_for_open = |viewer: &mut Viewer,
                                  pages: Vec<PageBox>,
                                  zoom: Zoom,
                                  continuous: bool,
                                  view_mode: layout::ViewMode,
                                  equalize: bool,
                                  rotation: u16,
                                  page: usize,
                                  anchor: Option<layout::Anchor>| {
                set_pages(viewer, pages);
                viewer.status = Status::Presenting;
                viewer.geometry = None;
                viewer.viewport = (0.0, 0.0);
                viewer.scroll = Scroll::default();
                viewer.zoom = zoom;
                viewer.continuous = continuous;
                viewer.view_mode = view_mode;
                viewer.equalize_widths = equalize;
                viewer.rotation = rotation;
                viewer.page = page;
                viewer.tab.anchor = anchor;
            };

            // 1. Continuous Fit Width (equalize off): never shows "100%" before first layout;
            //    first page-shaped frame and settled frame share identical scale, rect, and label.
            reset_for_open(
                viewer,
                exact.clone(),
                Zoom::FitWidth,
                true,
                layout::ViewMode::Single,
                false,
                0,
                1,
                None,
            );
            assert_eq!(
                viewer.zoom_label(),
                "–",
                "fit zoom label must never show fake 100% before first layout"
            );
            let frame1 = viewer.prepare(bounds, 1.0, false, cx);
            let scale1 = viewer.scale(viewer.viewport);
            let label1 = viewer.zoom_label();
            let rect1 = frame1.pages[0];
            let scroll1 = viewer.scroll;
            assert_eq!(label1, format!("{:.0}%", (1432.0 - 40.0) / 900.0 * 100.0));
            let frame2 = viewer.prepare(bounds, 1.0, false, cx);
            assert_eq!(viewer.scale(viewer.viewport), scale1);
            assert_eq!(viewer.zoom_label(), label1);
            assert_eq!(frame2.pages[0], rect1);
            assert_eq!(viewer.scroll, scroll1);

            // 2. Equalize widths on (page 1 narrower than document median).
            let mut eq_pages = vec![wide; 100];
            eq_pages[0] = narrow;
            reset_for_open(
                viewer,
                eq_pages,
                Zoom::FitWidth,
                true,
                layout::ViewMode::Single,
                true,
                0,
                1,
                None,
            );
            assert_eq!(viewer.zoom_label(), "–");
            let eq_frame1 = viewer.prepare(bounds, 1.0, false, cx);
            let eq_scale1 = viewer.scale(viewer.viewport);
            let eq_label1 = viewer.zoom_label();
            let eq_frame2 = viewer.prepare(bounds, 1.0, false, cx);
            assert_eq!(viewer.scale(viewer.viewport), eq_scale1);
            assert_eq!(viewer.zoom_label(), eq_label1);
            assert_eq!(eq_frame2.pages[0], eq_frame1.pages[0]);

            // 3. Continuous Fit Height and Paged Fit Height.
            for continuous in [true, false] {
                reset_for_open(
                    viewer,
                    exact.clone(),
                    Zoom::FitHeight,
                    continuous,
                    layout::ViewMode::Single,
                    false,
                    0,
                    1,
                    None,
                );
                assert_eq!(viewer.zoom_label(), "–");
                let fh1 = viewer.prepare(bounds, 1.0, false, cx);
                let fh_scale = viewer.scale(viewer.viewport);
                let fh_label = viewer.zoom_label();
                let fh2 = viewer.prepare(bounds, 1.0, false, cx);
                assert_eq!(viewer.scale(viewer.viewport), fh_scale);
                assert_eq!(viewer.zoom_label(), fh_label);
                assert_eq!(fh2.pages[0], fh1.pages[0]);
            }

            // 4. Facing and FacingFirstSingle modes.
            for mode in [
                layout::ViewMode::Facing,
                layout::ViewMode::FacingFirstSingle,
            ] {
                reset_for_open(
                    viewer,
                    exact.clone(),
                    Zoom::FitWidth,
                    true,
                    mode,
                    false,
                    0,
                    1,
                    None,
                );
                assert_eq!(viewer.zoom_label(), "–");
                let f1 = viewer.prepare(bounds, 1.0, false, cx);
                let s1 = viewer.scale(viewer.viewport);
                let l1 = viewer.zoom_label();
                let f2 = viewer.prepare(bounds, 1.0, false, cx);
                assert_eq!(viewer.scale(viewer.viewport), s1);
                assert_eq!(viewer.zoom_label(), l1);
                assert_eq!(f2.pages[0], f1.pages[0]);
            }

            // 5. View rotation (90 deg and 270 deg — page 90's 1100 pt height becomes widest).
            for rot in [90u16, 270u16] {
                reset_for_open(
                    viewer,
                    exact.clone(),
                    Zoom::FitWidth,
                    true,
                    layout::ViewMode::Single,
                    false,
                    rot,
                    1,
                    None,
                );
                assert_eq!(viewer.zoom_label(), "–");
                let r1 = viewer.prepare(bounds, 1.0, false, cx);
                let expected_rot = (1432.0 - 40.0) / 1100.0;
                assert!((viewer.scale(viewer.viewport) - expected_rot).abs() < 1e-6);
                let r2 = viewer.prepare(bounds, 1.0, false, cx);
                assert_eq!(r2.pages[0], r1.pages[0]);
            }

            // 6. Manual zoom (115%) shows exact 115% immediately even before first layout.
            reset_for_open(
                viewer,
                exact.clone(),
                Zoom::Manual(1.15),
                true,
                layout::ViewMode::Single,
                false,
                0,
                1,
                None,
            );
            assert_eq!(viewer.zoom_label(), "115%");
            let m1 = viewer.prepare(bounds, 1.0, false, cx);
            assert_eq!(viewer.zoom_label(), "115%");
            let m2 = viewer.prepare(bounds, 1.0, false, cx);
            assert_eq!(m2.pages[0], m1.pages[0]);

            // 7. Reopening with a saved reading position (`tab.anchor` at page 85).
            let saved_anchor = layout::Anchor {
                page: 85,
                page_x_fraction: 0.5,
                page_y_fraction: 0.35,
                viewport_x_fraction: 0.5,
                viewport_y_fraction: 0.0,
                affinity: layout::Affinity::Center,
                row_gap_fraction: None,
                pointer_y: None,
            };
            reset_for_open(
                viewer,
                exact,
                Zoom::FitWidth,
                true,
                layout::ViewMode::Single,
                false,
                0,
                85,
                Some(saved_anchor),
            );
            assert_eq!(viewer.zoom_label(), "–");
            let a1 = viewer.prepare(bounds, 1.0, false, cx);
            assert_eq!(viewer.page, 85);
            assert!(viewer.tab.anchor.is_none());
            let scroll_a1 = viewer.scroll;
            let a2 = viewer.prepare(bounds, 1.0, false, cx);
            assert_eq!(viewer.scroll, scroll_a1);
            assert_eq!(a2.pages[0], a1.pages[0]);

            // 8. Closing to Start page resets `viewport` so resizing before next open
            //    cannot compute a stale fit zoom label.
            viewer.close_session(cx);
            assert_eq!(viewer.viewport, (0.0, 0.0));
            assert_eq!(viewer.zoom_label(), "–");
        });
    }

    #[gpui::test]
    fn split_and_tab_move_paint_real_content_on_frame_1_with_zero_opening_indicator(
        cx: &mut gpui::TestAppContext,
    ) {
        tab::tests::with_reader(cx, |source, window, cx| {
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1000.), px(760.)));
            source.prepare(bounds, 1.0, false, cx);
            // Upload real tiles for every planned visible tile on the source pane.
            let mut generation = 1u64;
            while let Some(key) = source
                .document
                .as_mut()
                .and_then(|doc| doc.tiles.next_request(generation, &source.ledger))
            {
                let image = flat_picture(
                    key.rect[2].max(1),
                    key.rect[3].max(1),
                    image::Rgba([220, 215, 210, 255]),
                );
                let doc = source.document.as_mut().unwrap();
                assert!(matches!(
                    doc.tiles.delivered(generation, true, &mut source.ledger),
                    Delivery::Ready(_)
                ));
                doc.tiles.uploaded(&key, image, &mut source.ledger);
                generation += 1;
            }
            let painted_frame = source.prepare(bounds, 1.0, false, cx);
            let keys = keys_of(&painted_frame);
            assert!(!keys.is_empty());
            source.painted(keys, false, window, cx);

            // Split Down (same width -> exact tile hit on Frame 1) AND Split Right (half width -> stand-ins on Frame 1).
            let split_seed = source.linked_seed(cx).expect("linked seed");
            assert!(
                split_seed.initial.is_some(),
                "split must attach already-open Reader synchronously"
            );
            assert!(
                !split_seed.stand_ins.is_empty(),
                "split must carry cloned visible tiles"
            );
            let split_entity =
                cx.new(|cx| Viewer::tab(source.options.clone(), split_seed, window, cx));
            split_entity.update(cx, |split, cx| {
                assert!(split.document.is_some());
                assert!(matches!(split.status, Status::Open));
                assert!(
                    split.opening_indicator(window, cx).is_none(),
                    "split must never show opening indicator"
                );
                // Frame 1 at half width (Split Right): stand-ins cover Page 1 immediately.
                let half = Bounds::new(point(px(0.), px(0.)), size(px(500.), px(760.)));
                let frame1 = split.prepare(half, 1.0, false, cx);
                assert!(
                    !frame1.images.is_empty(),
                    "Split Right Frame 1 must paint stand-ins, never a blank page"
                );
                assert!(
                    !frame1
                        .shell_labels
                        .iter()
                        .any(|(_, label)| label.as_ref() == "1"),
                    "Split Right Frame 1 must paint Page 1 from stand-ins, not a blank shell"
                );
                assert!(split.opening_indicator(window, cx).is_none());
            });

            // Tab move (`snapshot`) at same width: exact tiles on Frame 1, zero indicator.
            let move_seed = source.snapshot(cx).expect("move snapshot");
            assert!(move_seed.initial.is_some());
            assert!(!move_seed.stand_ins.is_empty());
            let moved_entity =
                cx.new(|cx| Viewer::tab(source.options.clone(), move_seed, window, cx));
            moved_entity.update(cx, |moved, cx| {
                assert!(matches!(moved.status, Status::Open));
                assert!(moved.opening_indicator(window, cx).is_none());
                let frame1 = moved.prepare(bounds, 1.0, false, cx);
                assert!(
                    !frame1.images.is_empty(),
                    "moved tab Frame 1 must paint real tiles immediately"
                );
                assert!(frame1.shell_labels.is_empty());
            });
        });
    }

    /// The reader answers "cancelled" only to a view that withdrew the tile, so
    /// the answer starts no pause: a view that wants the tile again (a quick
    /// turn back) asks for it at once. Work the engine cancels while a view still
    /// wants it rests in the reader instead (`reader::tests`).
    #[gpui::test]
    fn a_cancelled_tile_is_asked_again_at_once(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = tab::tests::editable_tab("cancelled-tile", cx);
        let key = view.update(cx, |viewer, cx| {
            let key = viewer
                .document
                .as_mut()
                .unwrap()
                .tiles
                .next_visible_request(101, &viewer.ledger)
                .unwrap();
            answer(
                viewer,
                key.document,
                reader::RequestKind::Tile,
                failed(101, "cancelled", "interrupted"),
                cx,
            );
            key
        });
        cx.run_until_parked();
        view.update(cx, |viewer, _| {
            assert!(!viewer.retry_delayed());
            let tiles = &mut viewer.document.as_mut().unwrap().tiles;
            assert_eq!(tiles.next_visible_request(102, &viewer.ledger), Some(key));
        });
        let _ = fs::remove_dir_all(dir);
    }

    /// With full memory a new view process can be refused for a while.
    #[gpui::test]
    fn retry_asks_a_reader_without_a_process_which_the_same_plan_asked_once(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = tab::tests::editable_tab("refused-start", cx);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let (wake, _asked) = std::sync::mpsc::sync_channel(1);
        view.update(cx, |viewer, cx| {
            let document = viewer.document.as_mut().unwrap();
            let id = document.id;
            document.reader =
                reader::Reader::stopped(document.grant.clone(), document.pages.clone(), wake);
            document.session = document.reader.subscribe().0;
            let refused = Error::new("io", "Cannot allocate memory");
            viewer.reply(id, reader::RequestKind::Tile, None, Err(refused), None, cx);
        });
        let asked = |cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            cx.executor().advance_clock(Duration::from_millis(300));
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.run_until_parked();
            cx.read(|cx| {
                let document = view.read(cx).document.as_ref().unwrap();
                document.reader.active_requests()
            })
        };
        assert_eq!(asked(cx), 0, "the same plan");
        view.update(cx, |viewer, cx| viewer.retry_render(cx));
        assert!(asked(cx) > 0, "Retry");
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_page_with_a_cut_picture_is_painted_and_says_so(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = tab::tests::editable_tab("cut-picture", cx);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("page-notice").is_none());
        view.update(cx, |viewer, cx| {
            let mut generation = 1000;
            while let Some(key) = {
                let tiles = &mut viewer.document.as_mut().unwrap().tiles;
                tiles.next_visible_request(generation, &viewer.ledger)
            } {
                let [_, _, width, height] = key.rect;
                let tile = crate::engine::Tile {
                    generation,
                    width,
                    height,
                    reused: false,
                    fonts: None,
                    pixels: vec![200; (width * height * 4) as usize],
                };
                answer(
                    viewer,
                    key.document,
                    reader::RequestKind::Tile,
                    Ok(Reply::PartialTile(tile)),
                    cx,
                );
                generation += 1;
            }
            assert!(generation > 1000);
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.)));
            let frame = viewer.prepare(bounds, 1.0, false, cx);
            assert!(!frame.damaged.is_empty());
            assert!(frame.refused.is_empty());
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("page-notice").is_some());
        assert!(cx.read(|cx| {
            let doc = view.read(cx).document.as_ref().unwrap();
            doc.tiles.counts.delivered > 0 && !doc.tiles.has_refusal_for_page(1)
        }));
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn page_retry_follows_the_visible_raster(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = tab::tests::editable_tab("page-retry", cx);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let current = cx.read(|cx| view.read(cx).planned[0].clone());
        for (old, shown, retry) in [
            ("too-large", "process-lost", true),
            ("process-lost", "too-large", false),
        ] {
            view.update(cx, |viewer, cx| {
                let tiles = &mut viewer.document.as_mut().unwrap().tiles;
                let mut other = current.clone();
                other.scale = (f64::from_bits(current.scale) * 2.).to_bits();
                tiles.refuse(other, Error::new(old, "earlier zoom"));
                tiles.refuse(current.clone(), Error::new(shown, "current zoom"));
                cx.notify();
            });
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let card = cx.debug_bounds("page-notice").unwrap();
            cx.simulate_click(card.center(), gpui::Modifiers::none());
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            assert_eq!(cx.debug_bounds("page-notice").is_none(), retry, "{shown}");
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn refused_pdf_stops_requesting_sibling_tiles_and_the_next_page_still_renders(
        cx: &mut gpui::TestAppContext,
    ) {
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.)));
            viewer.continuous = false;
            viewer.zoom = Zoom::Manual(2.4);
            viewer.prepare(bounds, 1.0, false, cx);
            assert!(viewer.planned.iter().filter(|k| k.page == 1).count() > 1);
            let next = |v: &mut Viewer, generation| {
                v.document
                    .as_mut()
                    .unwrap()
                    .tiles
                    .next_visible_request(generation, &v.ledger)
            };
            let key = next(viewer, 101).unwrap();
            assert_eq!(key.page, 1);
            answer(
                viewer,
                key.document,
                reader::RequestKind::Tile,
                failed(101, "too-large", "scan"),
                cx,
            );
            for _ in 0..3 {
                let frame = viewer.prepare(bounds, 1.0, false, cx);
                assert_eq!(next(viewer, 102), None, "one refusal covers the raster");
                assert_eq!(frame.refused.len(), 1);
                assert_eq!(frame.refused[0].0.page, 1);
                assert!(viewer.document.as_ref().unwrap().tiles.at_rest());
            }
            viewer.jump(2);
            viewer.prepare(bounds, 1.0, false, cx);
            assert_eq!(next(viewer, 103).unwrap().page, 2);
            viewer.jump(1);
            viewer.prepare(bounds, 1.0, false, cx);
            viewer
                .document
                .as_mut()
                .unwrap()
                .tiles
                .cancelled(103, &mut viewer.ledger);
            assert_eq!(
                next(viewer, 104),
                None,
                "returning must not restart the loop"
            );
            viewer.zoom = Zoom::Manual(1.5);
            viewer.prepare(bounds, 1.0, false, cx);
            assert_eq!(next(viewer, 105).unwrap().page, 1, "a new zoom can draw");
        });
    }

    #[gpui::test]
    fn unloaded_page_shell_carries_faint_page_label_until_tiles_arrive(
        cx: &mut gpui::TestAppContext,
    ) {
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let page_box = sheet(612.0, 792.0);
            set_pages(viewer, vec![page_box; 10]);

            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.)));
            viewer.zoom = Zoom::Manual(2.4);
            viewer.prepare(bounds, 1.0, false, cx);
            viewer.jump(7);
            viewer.prepare(bounds, 1.0, false, cx);
            let geometry = viewer.geometry.clone().expect("geometry");
            let placed = viewer.place(&geometry, 1.0);
            let page7_idx = placed
                .iter()
                .position(|p| p.page == 7)
                .expect("page 7 visible");

            // Cold shell: page 7 has a faint page label so it is never mistaken
            // for a blank book page (D44).
            let cold_frame = viewer.frame(&placed, bounds, 1.0, cx.background_executor().now(), cx);
            assert!(
                cold_frame
                    .shell_labels
                    .iter()
                    .any(|(rect, label)| *rect == cold_frame.pages[page7_idx] && label == "7"),
                "expected faint page label '7' on unloaded shell, got {:?}",
                cold_frame.shell_labels
            );

            // At 240% zoom the page extends past the viewport; visible_shell_rect
            // clips to the visible viewport band so the label stays on screen.
            let clipped = visible_shell_rect(cold_frame.pages[page7_idx], bounds)
                .expect("visible intersection");
            assert!(clipped.top() >= bounds.top());
            assert!(clipped.bottom() <= bounds.bottom());

            // Once all sharp tiles for page 7 arrive, the shell label disappears.
            let doc = viewer.document.as_mut().unwrap();
            let mut req_id = 1u64;
            while let Some(key) = doc.tiles.next_request(req_id, &viewer.ledger) {
                assert_eq!(
                    doc.tiles.delivered(req_id, true, &mut viewer.ledger),
                    tiles::Delivery::Ready(key.clone())
                );
                let img = flat_picture(
                    key.rect[2].max(1),
                    key.rect[3].max(1),
                    image::Rgba([40, 40, 40, 255]),
                );
                doc.tiles.uploaded(&key, img, &mut viewer.ledger);
                req_id += 1;
            }
            let sharp_frame =
                viewer.frame(&placed, bounds, 1.0, cx.background_executor().now(), cx);
            assert!(
                sharp_frame
                    .shell_labels
                    .iter()
                    .all(|(_, label)| label != "7"),
                "loaded page 7 must not draw a shell label: {:?}",
                sharp_frame.shell_labels
            );
        });
    }

    #[gpui::test]
    fn the_disk_preview_waits_two_seconds_after_input_and_is_marked_for_the_engine(
        cx: &mut gpui::TestAppContext,
    ) {
        tab::tests::with_reader(cx, |viewer, _window, cx| {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("book.pdf");
            fs::write(&path, b"%PDF-1.4\n").unwrap();
            let opened = Readers::default().inert_pdf_pages(path, viewer.pages().to_vec());
            let hash = format!("{:064x}", 1);
            let cache = crate::preview_cache::open_document_with_hash(
                tmp.path(),
                &hash,
                viewer.pages().len(),
                1_000_000,
            )
            .unwrap()
            .cache;
            let doc = viewer.document.as_mut().unwrap();
            doc.session = opened.reader.subscribe().0;
            doc.preview_cache = Some(Arc::new(cache));
            let id = doc.id;
            viewer.rested = true;
            if !viewer.can_schedule_preview_warm(cx) {
                return; // A host with little memory draws no idle previews.
            }
            for (age, queued) in [(1900, vec![]), (2100, vec![(1, true)])] {
                viewer.backdate_last_input_for_test(Duration::from_millis(age));
                viewer.dispatch_next_idle_preview(id, cx);
                assert_eq!(opened.reader.queued_tiles(), queued, "{age} ms after input");
            }
        });
    }

    #[gpui::test]
    fn one_place_says_what_the_engine_may_be_asked_for(cx: &mut gpui::TestAppContext) {
        tab::tests::with_reader(cx, |viewer, window, cx| {
            viewer.toggle_sidebar(window, cx);
            let pages_cap = viewer.ledger.policy().in_flight.clamp(1, 2);
            let rows = viewer.ledger.policy().thumbnail_in_flight.max(1);
            viewer.rested = true;
            viewer.backdate_last_input_for_test(Duration::from_secs(3));
            let asks = viewer.engine_asks(cx);
            assert!(
                asks.pages == pages_cap
                    && asks.speculative
                    && !asks.rows_first
                    && asks.thumbnails == rows
            );
            assert!(asks.idle.unwrap() >= Duration::from_secs(3));

            let sash_id = viewer.sidebar_sash_id();
            crate::ui::Sash::set_dragging_for_test(
                sash_id.clone(),
                Some(272.0),
                window.window_handle().window_id(),
                cx,
            );
            let asks = viewer.engine_asks(cx);
            assert!(
                asks.pages == pages_cap
                    && asks.speculative
                    && asks.rows_first
                    && asks.thumbnails == 1
            );
            crate::ui::Sash::set_dragging_for_test(
                sash_id,
                None,
                window.window_handle().window_id(),
                cx,
            );

            viewer.quiet.moved = Some(cx.background_executor().now());
            assert_eq!(viewer.engine_asks(cx).idle, None);
            viewer.quiet.passing = true;
            let asks = viewer.engine_asks(cx);
            assert!(asks.pages == 1 && !asks.speculative && asks.thumbnails == 0);
            viewer.rested = false;
            assert_eq!(viewer.engine_asks(cx).idle, None);
        });
    }

    #[gpui::test]
    fn hidden_outline_rest_skips_the_whole_tree_without_a_trace(cx: &mut gpui::TestAppContext) {
        tab::tests::with_reader(cx, |viewer, window, cx| {
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1000.), px(760.)));
            viewer.prepare(bounds, 1.0, false, cx);
            deliver_tiles(viewer, &mut 1000);
            viewer.retire_painted_tiles(&viewer.planned.clone(), cx);
            let edits = viewer.document.as_mut().unwrap().edits.as_mut().unwrap();
            edits.import_metadata(crate::history::metadata::Metadata {
                bookmarks: Some(
                    (0..20_000)
                        .map(|i| json!({"title": format!("Title {i}"), "pageIndex": i % 4}))
                        .collect(),
                ),
                ..Default::default()
            });
            assert!(viewer.log.is_none());
            let mut rest = [Duration::ZERO; 7];
            let mut walk = rest;
            for (elapsed, baseline) in rest.iter_mut().zip(&mut walk) {
                viewer.rested = false;
                let start = Instant::now();
                viewer.check_rest(false, window, cx);
                *elapsed = start.elapsed();
                assert!(viewer.rested);
                // Calibrate against one pass over these titles on the same machine.
                let tree = viewer
                    .document
                    .as_ref()
                    .unwrap()
                    .edits
                    .as_ref()
                    .unwrap()
                    .metadata()
                    .bookmarks
                    .as_ref()
                    .unwrap();
                let start = Instant::now();
                for entry in tree {
                    std::hint::black_box(&entry["title"]);
                }
                *baseline = start.elapsed();
            }
            rest.sort();
            walk.sort();
            eprintln!("rest 20k {rest:?}, one pass {walk:?}");
            assert!(rest[3] < walk[3]);

            let dir = tempfile::tempdir().unwrap();
            let log = dir.path().join("rest.jsonl");
            viewer.log = Some(crate::workspace::session::Trace::open(&log).unwrap());
            viewer.rested = false;
            viewer.check_rest(false, window, cx);
            let record: Value = serde_json::from_slice(&std::fs::read(log).unwrap()).unwrap();
            assert_eq!(record["event"], "rest");
            assert_eq!(
                record["metadata"]["bookmarks"][19_999],
                json!(["Title 19999", 3, []])
            );
        });
    }

    #[gpui::test]
    fn preview_warming_waits_for_a_rest_and_skips_low_tier(cx: &mut gpui::TestAppContext) {
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let page_box = sheet(612.0, 792.0);
            let doc = viewer.document.as_mut().unwrap();
            doc.appearance = tiles::digest(br#"{"intent":"display"}"#);
            doc.pages = vec![page_box; 150];
            doc.pages_generation = doc.pages_generation.wrapping_add(1);

            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().join("preview-cache");
            let hash = format!("{:064x}", 0xdeadbeefu64);
            let opened =
                crate::preview_cache::open_document_with_hash(&root, &hash, 150, 1_000_000)
                    .unwrap();
            doc.preview_cache = Some(Arc::new(opened.cache));

            // Guardrails: warming is off while not rested or while the view moves.
            viewer.rested = false;
            assert!(!viewer.can_schedule_preview_warm_for_tier(crate::jobs::HostTier::Medium, cx));
            viewer.rested = true;
            viewer.quiet.moved = Some(cx.background_executor().now());
            assert!(!viewer.can_schedule_preview_warm_for_tier(crate::jobs::HostTier::Medium, cx));
            viewer.clear_quiet();
            assert!(viewer.can_schedule_preview_warm_for_tier(crate::jobs::HostTier::Medium, cx));

            // Low-tier hosts and constrained ledgers never run background preview warming.
            assert!(!viewer.can_schedule_preview_warm_for_tier(crate::jobs::HostTier::Low, cx));
            if let Some(doc) = viewer.document.as_mut() {
                doc.tiles.close(&mut viewer.ledger);
            }
            viewer.ledger = Ledger::new(crate::ledger::Policy::CONSTRAINED);
            assert!(!viewer.ledger.policy().read_ahead);
            assert!(!viewer.can_schedule_preview_warm_for_tier(crate::jobs::HostTier::High, cx));
        });
    }

    /// A scroll that brings another tile row into view changes the plan. A read
    /// answered meanwhile still belongs to the page in view.
    #[gpui::test]
    fn a_page_read_answered_during_a_scroll_is_kept(cx: &mut gpui::TestAppContext) {
        use crate::selection::{
            layer::{Layer, PageData, TextStatus},
            tests::inventory_partial,
        };
        let (dir, view, cx) = tab::tests::editable_tab("read-during-scroll", cx);
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(300.)));
        view.update(cx, |viewer, cx| {
            let doc = viewer.document.as_mut().unwrap();
            doc.text = Layer::default();
            let id = doc.id;
            viewer.zoom = Zoom::Manual(4.0);
            viewer.prepare(bounds, 1.0, false, cx);
            let sent = viewer.generation;
            let text = &mut viewer.document.as_mut().unwrap().text;
            assert!(text.request(sent, 1).is_some());

            viewer.scroll.top += 700.;
            viewer.prepare(bounds, 1.0, false, cx);
            assert!(viewer.generation > sent, "new tiles came into view");
            let text = &viewer.document.as_ref().unwrap().text;
            assert!(text.placement(1).is_some(), "the page is still in view");

            let reply = Ok(Reply::Data {
                generation: sent,
                data: None,
                payload: Vec::new(),
            });
            let read = Some(PageData::Text(inventory_partial()));
            viewer.reply(id, reader::RequestKind::Text, None, reply, read, cx);
            let text = &viewer.document.as_ref().unwrap().text;
            assert_eq!(text.status(1), TextStatus::Partial);
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn only_a_page_that_has_no_text_says_so_and_only_to_a_screen_reader(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::selection::{
            layer::{Layer, PageData, TextStatus},
            tests::{inventory_empty, inventory_partial},
        };

        let (dir, view, cx) = tab::tests::editable_tab("no-text-status-badge", cx);
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.)));

        let cases = [
            (
                "empty",
                Some(PageData::Text(inventory_empty())),
                TextStatus::Empty,
                "empty",
            ),
            (
                "partial",
                Some(PageData::Text(inventory_partial())),
                TextStatus::Partial,
                "partial",
            ),
            ("failed", None, TextStatus::Unavailable, "unavailable"),
        ];

        cx.simulate_accessibility_activation();
        for (label, payload, expected_status, expected_tag) in cases {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    let doc = viewer.document.as_mut().expect("document");
                    doc.text = Layer::default();
                    viewer.prepare(bounds, 1.0, false, cx);
                    let doc = viewer.document.as_mut().expect("document");
                    assert!(
                        doc.text.request(viewer.generation, 1).is_some(),
                        "{label}: request page text"
                    );
                    let received = doc.text.receive(viewer.generation, payload);
                    assert_eq!(received, Some(1), "{label}: text reply received");
                    assert_eq!(doc.text.status(1), expected_status, "{label}: enum status");
                    assert_eq!(
                        doc.text.status(1).as_str(),
                        expected_tag,
                        "{label}: diagnostic tag"
                    );
                    assert!(
                        viewer.overlay(window, cx).is_none(),
                        "{label}: no modal overlay"
                    );
                    assert!(
                        viewer.opening_indicator(window, cx).is_none(),
                        "{label}: no opening indicator"
                    );
                    let entity = cx.entity();
                    assert!(
                        viewer.collect_toasts("tab-1", &entity, cx).is_empty(),
                        "{label}: no toast replacement"
                    );
                    cx.notify();
                });
            });
            cx.refresh().unwrap();
            cx.run_until_parked();
            assert!(
                cx.debug_bounds("document-status").is_none(),
                "{label}: text-status badge must not be painted"
            );
            let tree = cx.update(|window, _| window.debug_a11y_tree_json().unwrap());
            {
                for forbidden in [
                    "No selectable text",
                    "Partial text",
                    "Text unavailable",
                    "document-status",
                    "Page 1.",
                ] {
                    assert!(
                        !tree.contains(forbidden),
                        "{label}: accessibility tree must not contain {forbidden:?}"
                    );
                }
            }
            assert_eq!(
                tree.contains("No text found on page 1."),
                label == "empty",
                "{label}: {tree}"
            );
        }

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn idle_preview_raster_respects_intrinsic_rotation_and_fits_tall_pages_without_cropping() {
        // 1. Intrinsically rotated 320x160 page (/Rotate 90, 180, 270) must pass its
        // intrinsic rotation to page_transform instead of 0 (R04.1).
        for rot in [90u16, 180, 270] {
            let page = PageBox {
                view_box: [0.0, 0.0, 320.0, 160.0],
                rotation: rot,
                user_unit: 1.0,
            };
            let (w, h, scale, transform_rot) = idle_preview_raster(page).unwrap();
            assert_eq!(
                transform_rot, rot,
                "intrinsic /Rotate {rot} must be preserved"
            );
            let (tw, th) = page.turned_size(0);
            assert_eq!(w, crate::preview_cache::PREVIEW_WIDTH_PX);
            assert!((scale - f64::from(w) / tw).abs() < 1e-6);
            assert_eq!(h, (th * scale).round() as u32);
        }

        // 2. Tall 160x1280 page: clamping height to 512 must also reduce scale & width
        // proportionally (64x512 at scale 0.4) instead of cropping half the page (R04.1).
        let tall = sheet(160.0, 1280.0);
        let (w, h, scale, rot) = idle_preview_raster(tall).unwrap();
        assert_eq!(rot, 0);
        assert_eq!(h, 512);
        assert_eq!(
            w, 64,
            "tall page preview must shrink width proportionally to fit 512px height"
        );
        assert!((scale - 512.0 / 1280.0).abs() < 1e-6);
    }

    #[gpui::test]
    fn paged_mode_at_rest_prefetches_complete_neighbours_with_zero_partial_turn_frames(
        cx: &mut gpui::TestAppContext,
    ) {
        tab::tests::with_reader(cx, |viewer, _, cx| {
            // Owner's scenario: 316-page book scan, Single-page mode (!continuous),
            // Fit Height at ~153% on a 2x Retina display.
            let page_box = sheet(462.0, 650.0);
            set_pages(viewer, vec![page_box; 316]);
            viewer.view_mode = layout::ViewMode::Single;
            viewer.continuous = false;
            viewer.zoom = Zoom::FitHeight;

            // 1035 px height - 40 px gutter = 995 px -> 995 / 650 = 1.5308x (153%) at 2x DPI.
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1400.), px(1035.)));
            viewer.jump(10);
            viewer.prepare(bounds, 2.0, false, cx);

            let p10_wanted = viewer.planned.clone();
            assert!(
                p10_wanted.len() >= 12,
                "expected multi-tile 2x Fit Height page, got {} tiles",
                p10_wanted.len()
            );

            // Settle visible page 10 AND all read-ahead tiles at rest.
            let mut gen_id = 1u64;
            {
                let doc = viewer.document.as_mut().unwrap();
                while let Some(key) = doc.tiles.next_request(gen_id, &viewer.ledger) {
                    assert_eq!(
                        doc.tiles.delivered(gen_id, true, &mut viewer.ledger),
                        tiles::Delivery::Ready(key.clone())
                    );
                    let img = flat_picture(
                        key.rect[2].clamp(1, 4),
                        key.rect[3].clamp(1, 4),
                        image::Rgba([240, 240, 240, 255]),
                    );
                    doc.tiles.uploaded(&key, img, &mut viewer.ledger);
                    gen_id += 1;
                }
                for key in &p10_wanted {
                    doc.tiles.painted(key, &mut viewer.ledger);
                }
                doc.tiles.frame_painted(&mut viewer.ledger);
            }

            // Both N+1 (page 11) and N-1 (page 9) must be in viewer.ahead and completely ready!
            let ahead_p11 = ahead_on(viewer, 11);
            let ahead_p9 = ahead_on(viewer, 9);
            assert_eq!(
                ahead_p11.len(),
                p10_wanted.len(),
                "paged mode at rest must prefetch all tiles of N+1"
            );
            assert_eq!(
                ahead_p9.len(),
                p10_wanted.len(),
                "paged mode at rest must prefetch all tiles of N-1"
            );

            // Turn forward to page 11: Frame 1 must paint ALL visible tiles with 0 partial frames
            // and 0 new visible tile requests!
            viewer.turn(true);
            assert_eq!(viewer.page, 11);
            let frame11 = viewer.prepare(bounds, 2.0, false, cx);
            let p11_wanted = viewer.planned.clone();
            assert_eq!(
                frame11.images.len(),
                p11_wanted.len(),
                "turning to prefetched page 11 must paint every tile on Frame 1 (0 patchwork)"
            );
            assert_eq!(
                viewer.document.as_ref().unwrap().tiles.missing(),
                0,
                "prefetched page 11 must need 0 missing tiles"
            );
            assert!(
                tiles_of(viewer).all_ready(&p11_wanted),
                "all tiles of page 11 must be ready immediately after rest"
            );

            // Turn back to page 10 and then to page 9: direction updates to backward (-1)
            // so page 8 comes ahead of page 10 in ahead order.
            viewer.turn(false);
            viewer.prepare(bounds, 2.0, false, cx);
            viewer.turn(false);
            assert_eq!(viewer.page, 9);
            let frame9 = viewer.prepare(bounds, 2.0, false, cx);
            assert_eq!(
                frame9.images.len(),
                viewer.planned.len(),
                "turning back to prefetched page 9 must paint every tile on Frame 1"
            );
            assert_eq!(
                viewer.ahead.first().map(|k| k.page),
                Some(8),
                "backward turn must prioritize N-1 (page 8) first in read-ahead"
            );

            // Facing mode at rest must prefetch complete next and previous spreads.
            viewer.view_mode = layout::ViewMode::Facing;
            viewer.jump(5);
            viewer.prepare(bounds, 2.0, false, cx);
            let ahead_pages: std::collections::BTreeSet<u32> =
                viewer.ahead.iter().map(|k| k.page).collect();
            assert!(
                ahead_pages.contains(&7) && ahead_pages.contains(&8),
                "facing paged mode must prefetch full next spread (7, 8), got {ahead_pages:?}"
            );
            assert!(
                ahead_pages.contains(&3) && ahead_pages.contains(&4),
                "facing paged mode must prefetch full previous spread (3, 4), got {ahead_pages:?}"
            );
        });
    }

    #[gpui::test]
    fn sharp_turns_after_jumps_direction_changes_and_the_last_page(cx: &mut gpui::TestAppContext) {
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let page_box = sheet(504.0, 715.68);
            {
                set_pages(viewer, vec![page_box; 13]);
            }
            viewer.view_mode = layout::ViewMode::Single;
            viewer.continuous = false;
            viewer.zoom = Zoom::Manual(3.07);

            let mut gen_id = 1u64;
            let settle_view = |viewer: &mut Viewer,
                               bounds: Bounds<Pixels>,
                               scale: f32,
                               gen_id: &mut u64,
                               cx: &mut Context<Viewer>| {
                for _ in 0..4 {
                    viewer.prepare(bounds, scale, false, cx);
                    let wanted = viewer.planned.clone();
                    let doc = viewer.document.as_mut().unwrap();
                    while let Some(key) = doc
                        .tiles
                        .next_visible_request(*gen_id, &viewer.ledger)
                        .or_else(|| doc.tiles.next_base_request(*gen_id))
                        .or_else(|| doc.tiles.next_ahead_request(*gen_id, &viewer.ledger))
                    {
                        assert_eq!(
                            doc.tiles.delivered(*gen_id, true, &mut viewer.ledger),
                            tiles::Delivery::Ready(key.clone())
                        );
                        let img = flat_picture(
                            key.rect[2].clamp(1, 4),
                            key.rect[3].clamp(1, 4),
                            image::Rgba([240, 240, 240, 255]),
                        );
                        doc.tiles.uploaded(&key, img, &mut viewer.ledger);
                        *gen_id += 1;
                    }
                    for key in &wanted {
                        doc.tiles.painted(key, &mut viewer.ledger);
                    }
                    doc.tiles.frame_painted(&mut viewer.ledger);
                }
            };

            // 1. 1400x1035 @ 2x Retina, 307% zoom (24 tiles/page + whole-page underlay):
            // turn forward 1 -> 2 -> 3 -> 4 and rest; page 5 must have ALL 24 tiles ready.
            let bounds_retina = Bounds::new(point(px(0.), px(0.)), size(px(1400.), px(1035.)));
            viewer.jump(1);
            settle_view(viewer, bounds_retina, 2.0, &mut gen_id, cx);
            let tiles_per_page = viewer.planned.len();
            assert_eq!(tiles_per_page, 24);
            for target in 2..=4 {
                viewer.turn(true);
                assert_eq!(viewer.page, target);
                settle_view(viewer, bounds_retina, 2.0, &mut gen_id, cx);
            }
            let ahead_p5 = ahead_on(viewer, 5);
            assert_eq!(ahead_p5.len(), tiles_per_page);
            assert!(
                viewer.document.as_ref().unwrap().tiles.all_ready(&ahead_p5),
                "after turn to page 4 and rest at 307%/2x, page 5 must have all 24 tiles ready"
            );
            // Turn forward to page 5: Frame 1 paints sharp with 0 missing tiles.
            viewer.turn(true);
            let frame5 = viewer.prepare(bounds_retina, 2.0, false, cx);
            assert_eq!(frame5.images.len(), tiles_per_page);
            assert_eq!(viewer.document.as_ref().unwrap().tiles.missing(), 0);

            // 2. Direction change: turn back to page 4 and rest; page 3 is first and all ready.
            viewer.turn(false);
            assert_eq!(viewer.page, 4);
            settle_view(viewer, bounds_retina, 2.0, &mut gen_id, cx);
            assert_eq!(viewer.ahead.first().map(|k| k.page), Some(3));
            let ahead_p3 = ahead_on(viewer, 3);
            assert_eq!(ahead_p3.len(), tiles_per_page);
            assert!(
                viewer.document.as_ref().unwrap().tiles.all_ready(&ahead_p3),
                "after direction change to backward, page 3 must have all 24 tiles ready"
            );

            // Turn from the bottom, wheel back to the bottom, then follow a bookmark.
            viewer.scroll_by(0., 3000.);
            settle_view(viewer, bounds_retina, 2., &mut gen_id, cx);
            viewer.turn(true);
            settle_view(viewer, bounds_retina, 2., &mut gen_id, cx);
            assert_eq!(ahead_on(viewer, 6).len(), tiles_per_page);
            viewer.scroll_by(0., -40.);
            settle_view(viewer, bounds_retina, 2., &mut gen_id, cx);
            assert_eq!(ahead_on(viewer, 3).len(), tiles_per_page);
            viewer.explicit_anchor(Anchor::page_start(9), None, cx);
            settle_view(viewer, bounds_retina, 2., &mut gen_id, cx);
            assert_eq!(ahead_on(viewer, 10).len(), tiles_per_page);

            // 3. Last page: jump to page 13 (forward direction) and rest; page 12 is ready.
            viewer.turn(true);
            viewer.jump(13);
            settle_view(viewer, bounds_retina, 2.0, &mut gen_id, cx);
            let ahead_p12 = ahead_on(viewer, 12);
            assert_eq!(ahead_p12.len(), tiles_per_page);
            assert!(
                tiles_of(viewer).all_ready(&ahead_p12),
                "on the last page, page 12 must have all 24 tiles ready"
            );

            // 4. 4K window (1920x1080 @ 2x = 3840x2160 device px) at 307% on Small (4 GiB) tier:
            // next page has all 40 tiles ready, and page behind is not queued beyond 1 next view.
            close_tiles(viewer);
            let wide_page = sheet(640.0, 800.0);
            set_pages(viewer, vec![wide_page; 13]);
            viewer.planned.clear();
            viewer.ahead.clear();
            let small_pool = crate::ledger::Pool::new(crate::ledger::Policy::for_memory(Some(
                4 * 1024 * 1024 * 1024,
            )));
            viewer.ledger = small_pool.join();
            let bounds_4k = Bounds::new(point(px(0.), px(0.)), size(px(1920.), px(1080.)));
            viewer.jump(3);
            settle_view(viewer, bounds_4k, 2.0, &mut gen_id, cx);
            viewer.turn(true);
            assert_eq!(viewer.page, 4);
            settle_view(viewer, bounds_4k, 2.0, &mut gen_id, cx);
            let tiles_4k = viewer.planned.len();
            assert!(
                tiles_4k >= 40,
                "expected >= 40 tiles for 4K window at 307%, got {tiles_4k}"
            );
            let ahead_pages_4k: std::collections::BTreeSet<u32> =
                viewer.ahead.iter().map(|k| k.page).collect();
            assert_eq!(
                ahead_pages_4k,
                std::collections::BTreeSet::from([5]),
                "4 GiB tier on 4K window must queue only the one next view (page 5)"
            );
            let ahead_p5_4k = ahead_on(viewer, 5);
            assert_eq!(ahead_p5_4k.len(), tiles_4k);
            assert!(
                tiles_of(viewer).all_ready(&ahead_p5_4k),
                "4K window on 4 GiB tier must settle all {tiles_4k} tiles of next page 5"
            );
            assert!(viewer.ledger.used() <= viewer.ledger.share());

            // With only 768 MiB free, the nearest wheel strip still fits.
            close_tiles(viewer);
            set_pages(viewer, vec![sheet(595., 845.); 13]);
            let bounds_4k = Bounds::new(point(px(0.), px(0.)), size(px(1869.), px(912.)));
            viewer.ledger = Pool::for_mode_with_available(
                Default::default(),
                Some(8 << 30),
                Some(768 << 20),
                None,
            )
            .join();
            viewer.continuous = true;
            viewer.geometry = None;
            viewer.jump(1);
            settle_view(viewer, bounds_4k, 2., &mut gen_id, cx);
            viewer.scroll_by(0., 820.);
            let strip = viewer.prepare(bounds_4k, 2., false, cx);
            assert!(!strip.waiting && !strip.images.is_empty());

            // At 307% the rows below the first screen leave less than one
            // screen in the wheel budget. The first Next must still be sharp.
            close_tiles(viewer);
            viewer.ledger = Pool::for_memory(Some(8 << 30)).join();
            viewer.continuous = true;
            viewer.geometry = None;
            viewer.jump(1);
            settle_view(viewer, bounds_4k, 2.0, &mut gen_id, cx);
            viewer.turn(true);
            let frame = viewer.prepare(bounds_4k, 2.0, false, cx);
            assert_eq!(viewer.page, 2);
            assert!(!frame.waiting && !frame.images.is_empty());
            viewer.jump(13);
            settle_view(viewer, bounds_4k, 2., &mut gen_id, cx);
            viewer.turn(false);
            let previous = viewer.prepare(bounds_4k, 2., false, cx);
            assert!(!previous.waiting && !previous.images.is_empty());
        });
    }

    #[gpui::test]
    fn paged_facing_first_single_reserves_cover_to_spread_and_spread_to_last_page(
        cx: &mut gpui::TestAppContext,
    ) {
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let page_box = sheet(504.0, 715.68);
            close_tiles(viewer);
            set_pages(viewer, vec![page_box; 4]);
            viewer.planned.clear();
            viewer.ahead.clear();
            let small_pool = crate::ledger::Pool::new(crate::ledger::Policy::for_memory(Some(
                4 * 1024 * 1024 * 1024,
            )));
            viewer.ledger = small_pool.join();
            viewer.view_mode = layout::ViewMode::FacingFirstSingle;
            viewer.continuous = false;
            viewer.zoom = Zoom::Manual(1.2);
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1400.), px(1035.)));
            let mut gen_id = 1u64;

            let settle_view = |viewer: &mut Viewer, gen_id: &mut u64, cx: &mut Context<Viewer>| {
                for _ in 0..8 {
                    viewer.prepare(bounds, 2.0, false, cx);
                    let wanted = viewer.planned.clone();
                    let mut progressed = false;
                    let doc = viewer.document.as_mut().unwrap();
                    while let Some(key) = doc
                        .tiles
                        .next_visible_request(*gen_id, &viewer.ledger)
                        .or_else(|| doc.tiles.next_base_request(*gen_id))
                        .or_else(|| doc.tiles.next_ahead_request(*gen_id, &viewer.ledger))
                    {
                        progressed = true;
                        assert_eq!(
                            doc.tiles.delivered(*gen_id, true, &mut viewer.ledger),
                            tiles::Delivery::Ready(key.clone())
                        );
                        let img = flat_picture(
                            key.rect[2].clamp(1, 4),
                            key.rect[3].clamp(1, 4),
                            image::Rgba([240, 240, 240, 255]),
                        );
                        doc.tiles.uploaded(&key, img, &mut viewer.ledger);
                        *gen_id += 1;
                    }
                    for key in &wanted {
                        doc.tiles.painted(key, &mut viewer.ledger);
                    }
                    doc.tiles.frame_painted(&mut viewer.ledger);
                    if !progressed && !doc.tiles.needs_plan() {
                        break;
                    }
                }
            };

            // 1. Single cover page 1 -> coming spread [2, 3]: both pages must be settled
            // together even under the 4 GiB tier's tighter cap.
            viewer.jump(1);
            settle_view(viewer, &mut gen_id, cx);
            let ahead_cover: std::collections::BTreeSet<u32> =
                viewer.ahead.iter().map(|k| k.page).collect();
            assert_eq!(
                ahead_cover,
                std::collections::BTreeSet::from([2, 3]),
                "cover page must queue the full coming spread [2, 3]"
            );
            assert!(
                tiles_of(viewer).all_ready(&viewer.ahead),
                "both pages of the coming spread after the cover must be admitted and ready"
            );

            // 2. Spread [2, 3] -> single last page [4]: only page 4 is admitted on 4 GiB.
            viewer.turn(true);
            assert_eq!(viewer.page, 2);
            settle_view(viewer, &mut gen_id, cx);
            let ahead_spread: std::collections::BTreeSet<u32> =
                viewer.ahead.iter().map(|k| k.page).collect();
            assert_eq!(
                ahead_spread,
                std::collections::BTreeSet::from([4]),
                "4 GiB tier on spread [2, 3] must queue only single last page 4"
            );
            assert!(
                tiles_of(viewer).all_ready(&viewer.ahead),
                "single last page 4 after spread [2, 3] must be admitted and ready"
            );
            assert!(viewer.ledger.used() <= viewer.ledger.share());
        });
    }

    #[gpui::test]
    fn continuous_mode_keeps_leading_edge_read_ahead_and_constrained_reads_nothing(
        cx: &mut gpui::TestAppContext,
    ) {
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let page_box = sheet(462.0, 650.0);
            set_pages(viewer, vec![page_box; 40]);
            viewer.view_mode = layout::ViewMode::Single;
            viewer.continuous = true;
            viewer.zoom = Zoom::FitHeight;

            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1400.), px(1035.)));
            viewer.jump(10);
            viewer.prepare(bounds, 2.0, false, cx);

            let ahead_pages: std::collections::BTreeSet<u32> =
                viewer.ahead.iter().map(|k| k.page).collect();
            assert!(
                ahead_pages.contains(&11),
                "continuous mode at rest must prefetch leading-edge next page (11), got {ahead_pages:?}"
            );
            assert!(
                !ahead_pages.contains(&9),
                "continuous mode must stay on leading-edge read-ahead rather than holding opposite neighbour (9), got {ahead_pages:?}"
            );

            // Constrained (<=2 GiB) tier must read nothing ahead in either mode.
            // Release tiles from the previous ledger before swapping pools.
            {
                close_tiles(viewer);
            }
            viewer.planned.clear();
            viewer.ahead.clear();
            let constrained_pool = crate::ledger::Pool::new(crate::ledger::Policy::CONSTRAINED);
            viewer.ledger = constrained_pool.join();
            viewer.continuous = false;
            viewer.prepare(bounds, 2.0, false, cx);
            assert!(
                viewer.ahead.is_empty(),
                "constrained tier must not prefetch in paged mode"
            );
        });
    }

    #[gpui::test]
    fn close_session_cold_releases_in_flight_viewport_and_rail_leases(
        cx: &mut gpui::TestAppContext,
    ) {
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let doc = viewer.document.as_mut().unwrap();
            let viewport_key = TileKey {
                document: doc.id,
                revision: Arc::clone(&doc.revision),
                exact_placement: false,
                appearance: 0,
                page: 1,
                rotation: 0,
                scale: 512,
                raster: (512, 512),
                rect: [0, 0, 512, 512],
            };
            let rail_key = TileKey {
                document: doc.id,
                revision: Arc::clone(&doc.revision),
                exact_placement: false,
                appearance: 0,
                page: 1,
                rotation: 0,
                scale: 128,
                raster: (128, 128),
                rect: [0, 0, 128, 128],
            };
            doc.tiles.plan_with_rail(
                vec![viewport_key.clone()],
                vec![rail_key.clone()],
                Vec::new(),
                Vec::new(),
                &mut viewer.ledger,
            );
            assert_eq!(
                doc.tiles.next_visible_request(1, &viewer.ledger),
                Some(viewport_key)
            );
            assert_eq!(
                doc.tiles.next_rail_request(2, &viewer.ledger),
                Some(rail_key)
            );
            assert!(
                viewer.ledger.used() > 0,
                "in-flight viewport and rail requests must hold ledger budget before cold close"
            );

            viewer.close_session_cold(cx);
            assert!(
                viewer.ledger.is_empty(),
                "close_session_cold must release in-flight viewport and rail leases (used={}, leases={})",
                viewer.ledger.used(),
                viewer.ledger.leases()
            );
        });
    }

    #[gpui::test]
    fn cold_paged_turn_holds_previous_page_until_the_new_one_is_whole_or_refused(
        cx: &mut gpui::TestAppContext,
    ) {
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let page_box = sheet(462.0, 650.0);
            set_pages(viewer, vec![page_box; 40]);
            viewer.view_mode = layout::ViewMode::Single;
            viewer.continuous = false;
            viewer.zoom = Zoom::FitHeight;

            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1400.), px(1035.)));
            viewer.jump(1);
            viewer.prepare(bounds, 2.0, false, cx);

            // Settle page 1 completely so it becomes `last_complete_frame`.
            let p1_wanted = viewer.planned.clone();
            assert!(p1_wanted.len() >= 6);
            let mut gen_id = 1u64;
            {
                let doc = viewer.document.as_mut().unwrap();
                for _ in 0..p1_wanted.len() {
                    let key = doc
                        .tiles
                        .next_visible_request(gen_id, &viewer.ledger)
                        .expect("p1 visible tile");
                    assert_eq!(
                        doc.tiles.delivered(gen_id, true, &mut viewer.ledger),
                        tiles::Delivery::Ready(key.clone())
                    );
                    let img = flat_picture(
                        key.rect[2].clamp(1, 4),
                        key.rect[3].clamp(1, 4),
                        image::Rgba([220, 220, 220, 255]),
                    );
                    doc.tiles.uploaded(&key, img, &mut viewer.ledger);
                    gen_id += 1;
                }
            }
            let frame1 = viewer.prepare(bounds, 2.0, false, cx);
            assert_eq!(frame1.images.len(), p1_wanted.len());
            assert!(viewer.last_complete_frame.is_some());

            // Jump to cold page 25 (not prefetched) and also plant a cached thumbnail on page 25
            // to prove a normal page turn NEVER shows a blurred thumbnail stand-in.
            let thumb25_key = viewer.thumbnail_key_for(24, 128).expect("thumb25 key");
            let thumb25_img = flat_picture(4, 4, image::Rgba([100, 100, 100, 255]));
            viewer
                .document
                .as_mut()
                .unwrap()
                .tiles
                .insert_cached_thumbnail(thumb25_key, thumb25_img, &mut viewer.ledger);

            viewer.jump(25);
            let held_frame = viewer.prepare(bounds, 2.0, false, cx);
            assert_eq!(
                held_frame.images.len(),
                p1_wanted.len(),
                "a cold page turn must keep showing the previous complete page"
            );
            assert!(
                held_frame.shell_labels.is_empty(),
                "held previous page must not flash a numbered shell"
            );
            assert!(
                held_frame.images.iter().all(|(_, _, key)| key.is_none()),
                "held previous-page images must not report new TileKeys as painted"
            );

            // Upload only half of page 25's tiles while the page is held:
            // must STILL keep showing the previous page, zero patchwork!
            let p25_wanted = viewer.planned.clone();
            {
                let doc = viewer.document.as_mut().unwrap();
                for _ in 0..(p25_wanted.len() / 2) {
                    let key = doc
                        .tiles
                        .next_visible_request(gen_id, &viewer.ledger)
                        .expect("p25 half tile");
                    assert_eq!(
                        doc.tiles.delivered(gen_id, true, &mut viewer.ledger),
                        tiles::Delivery::Ready(key.clone())
                    );
                    let img = flat_picture(4, 4, image::Rgba([200, 200, 200, 255]));
                    doc.tiles.uploaded(&key, img, &mut viewer.ledger);
                    gen_id += 1;
                }
            }
            let partial_during_hold = viewer.prepare(bounds, 2.0, false, cx);
            assert_eq!(partial_during_hold.images.len(), p1_wanted.len());
            assert_eq!(tiles_of(viewer).counts.partial_visible_tile_frames, 0);

            // Upload remaining tiles of page 25 -> whole page swaps in on one frame!
            {
                let doc = viewer.document.as_mut().unwrap();
                while let Some(key) = doc.tiles.next_visible_request(gen_id, &viewer.ledger) {
                    assert_eq!(
                        doc.tiles.delivered(gen_id, true, &mut viewer.ledger),
                        tiles::Delivery::Ready(key.clone())
                    );
                    let img = flat_picture(4, 4, image::Rgba([200, 200, 200, 255]));
                    doc.tiles.uploaded(&key, img, &mut viewer.ledger);
                    gen_id += 1;
                }
            }
            let complete25 = viewer.prepare(bounds, 2.0, false, cx);
            assert_eq!(complete25.images.len(), p25_wanted.len());
            assert!(complete25.shell_labels.is_empty());
            assert!(viewer.page_turn_hold.is_none());

            // A refused target ends the hold at once, with its Retry.
            viewer.jump(10);
            viewer.prepare(bounds, 2.0, false, cx);
            assert!(viewer.page_turn_hold.is_some());
            let refused = viewer.planned[0].clone();
            viewer
                .document
                .as_mut()
                .unwrap()
                .tiles
                .refuse(refused, crate::engine::Error::new("too-large", "scan"));
            let frame = viewer.prepare(bounds, 2.0, false, cx);
            assert!(frame.images.is_empty());
            assert_eq!(frame.refused.len(), 1);
            assert!(viewer.page_turn_hold.is_none());
            assert_eq!(tiles_of(viewer).counts.partial_visible_tile_frames, 0);
        });
    }

    #[gpui::test]
    fn free_memory_releases_hidden_thumbnails_without_another_paint(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = tab::tests::uneditable_tab("free-hidden-thumbnail", cx);
        view.update(cx, |viewer, cx| {
            let key = TileKey {
                document: 1,
                revision: Arc::from("rev-1"),
                exact_placement: false,
                appearance: 0,
                page: 3,
                rotation: 0,
                scale: 1.0f64.to_bits(),
                raster: (16, 16),
                rect: [0, 0, 16, 16],
            };
            // First paint a cached thumbnail, then hide this tab. It will not paint
            // again during Free Memory. Retired stand-ins on that tab must go too.
            viewer.set_pane_visible(true);
            let make = || page_picture(image::RgbaImage::new(16, 16)).unwrap();
            let thumbnail = make();
            let rotated = make();
            let already_retired = make();
            let thumbnails_ref = Arc::downgrade(&thumbnail);
            let rotated_ref = Arc::downgrade(&rotated);
            let retired_ref = Arc::downgrade(&already_retired);
            let document = viewer.document.as_mut().unwrap();
            assert!(document.tiles.insert_cached_thumbnail(
                key.clone(),
                thumbnail,
                &mut viewer.ledger,
            ));
            document.tiles.painted(&key, &mut viewer.ledger);
            document.rotated_stand_ins.insert((key, 90), rotated);
            document.dropped_stand_ins.push(already_retired);
            let page = viewer.page;
            viewer.set_pane_visible(false);
            let freed = viewer.free_rebuildable_caches(cx).0;
            assert_eq!(viewer.page, page);
            assert!(freed >= 16 * 16 * 4);
            assert!(
                thumbnails_ref.upgrade().is_none(),
                "a freed thumbnail is still held"
            );
            assert!(
                rotated_ref.upgrade().is_none(),
                "a freed stand-in is still held"
            );
            assert!(
                retired_ref.upgrade().is_none(),
                "a previously retired stand-in is still held"
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Delivers every visible tile the view still waits for.
    pub(super) fn deliver_tiles(viewer: &mut Viewer, generation: &mut u64) {
        let document = viewer.document.as_mut().unwrap();
        while let Some(key) = document
            .tiles
            .next_visible_request(*generation, &viewer.ledger)
        {
            document
                .tiles
                .delivered(*generation, true, &mut viewer.ledger);
            let image = page_picture(image::RgbaImage::new(4, 4)).unwrap();
            document.tiles.uploaded(&key, image, &mut viewer.ledger);
            *generation += 1;
        }
    }

    #[gpui::test]
    fn q75_held_turn_consumes_annotation_and_text_gestures(cx: &mut gpui::TestAppContext) {
        use crate::selection::{layer::PageData, tests::inventory_partial};
        use evb_pointer::{PointerSample, Source};
        use gpui::Modifiers;

        for (source, tool) in [
            (Source::Mouse, Some(editor::Tool::Note)),
            (Source::Eraser, Some(editor::Tool::Note)),
            (Source::Mouse, None),
        ] {
            let (dir, view, cx) = tab::tests::editable_tab("held-annotation", cx);
            cx.update(|window, cx| {
                cx.global_mut::<Settings>().active.pen_tablet_mode = source == Source::Eraser;
                view.update(cx, |viewer, cx| {
                    viewer.view_mode = layout::ViewMode::Single;
                    viewer.continuous = false;
                    viewer.zoom = Zoom::FitHeight;
                    if let Some(tool) = tool {
                        viewer.arm(tool, cx);
                    }
                    let (_, mut edits) = viewer.edit_snapshot().unwrap();
                    edits
                        .ink(1, &[vec![[0.4, 0.5], [0.6, 0.5]]], "#123456", 2., 1.)
                        .unwrap();
                    viewer.commit_edits(edits, cx);
                    viewer.jump(1);
                });
                window.draw(cx).clear(cx);
                view.update(cx, |viewer, _| deliver_tiles(viewer, &mut 1000));
                window.draw(cx).clear(cx);
                view.update(cx, |viewer, _| viewer.jump(2));
                window.draw(cx).clear(cx);
            });
            let [start, end] = view.update(cx, |viewer, _| {
                assert!(viewer.page_turn_hold.is_some());
                let text = &mut viewer.document.as_mut().unwrap().text;
                let placement = text.placement(2).unwrap();
                if tool.is_some() {
                    let start = placement.bounds.center();
                    return [start, start + point(px(8.), px(0.))];
                }
                *text = Default::default();
                text.place(std::iter::once(placement));
                assert!(text.request(1, 2).is_some());
                assert_eq!(
                    text.receive(1, Some(PageData::Text(inventory_partial()))),
                    Some(2)
                );
                let [a, _, _, d, x, y] = placement.matrix;
                [110., 130.].map(|u| point(px((a * u + x) as f32), px((d * 700. + y) as f32)))
            });
            let gesture = |cx: &mut gpui::VisualTestContext| {
                PointerSample::new(source).dispatch(|| {
                    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
                    cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
                    cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
                });
            };
            gesture(cx);
            cx.read(|cx| {
                let viewer = view.read(cx);
                assert!(viewer.page_turn_hold.is_none());
                assert!(viewer.note_draft(cx).is_none());
                assert_eq!(viewer.editor.tool, tool);
                assert!(!viewer.document.as_ref().unwrap().text.has_selection());
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                assert_eq!(edits.live().count(), 1);
                assert!(edits.undo());
                assert_eq!(edits.live().count(), 0, "only the fixture ink was added");
                assert!(!edits.can_undo());
            });
            gesture(cx);
            cx.read(|cx| {
                let viewer = view.read(cx);
                if tool.is_none() {
                    assert!(viewer.document.as_ref().unwrap().text.has_selection());
                } else if source == Source::Mouse {
                    assert!(viewer.note_draft(cx).unwrap().sticky_note());
                } else {
                    assert_eq!(viewer.edit_snapshot().unwrap().1.live().count(), 0);
                }
            });
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[gpui::test]
    fn held_page_turn_draws_no_new_page_mark_and_ends_at_its_limit(cx: &mut gpui::TestAppContext) {
        use crate::selection::{layer::PageData, tests::inventory_partial};
        cx.executor().allow_parking();
        // The fixture's first word, as a match on page 25.
        let word = inventory_partial()
            .text()
            .split_whitespace()
            .next()
            .unwrap()
            .to_owned();
        let length = word.encode_utf16().count();
        let (dir, view, cx) = tab::tests::editable_tab("held-turn-marks", cx);
        let mut generation = 1000;
        // Takes the search request, so that no search thread replaces the match given below.
        let _search = view.update(cx, |viewer, cx| {
            let revision = viewer.document.as_ref().unwrap().revision.clone();
            viewer
                .shared()
                .unwrap()
                .update(cx, |shared, _| shared.search.observe_requests(&revision))
        });
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let document = viewer.document.as_mut().unwrap();
                document.pages = vec![document.pages[0]; 40];
                document.pages_generation = document.pages_generation.wrapping_add(1);
                viewer.view_mode = layout::ViewMode::Single;
                viewer.continuous = false;
                viewer.zoom = Zoom::FitHeight;
                viewer.focus_search(window, cx);
                viewer.run_search(&word, cx);
                viewer.found_mut().unwrap().results = vec![crate::search::Hit {
                    page_number: 25,
                    page_match_index: 0,
                    match_index: 0,
                    start_offset: 0,
                    end_offset: length,
                    excerpt: crate::search::Excerpt {
                        prefix: false,
                        suffix: false,
                        before: String::new(),
                        matched: word.clone(),
                        after: String::new(),
                    },
                }];
                viewer.jump(1);
            });
            window.draw(cx).clear(cx);
            view.update(cx, |viewer, _| deliver_tiles(viewer, &mut generation));
            window.draw(cx).clear(cx);
            view.update(cx, |viewer, _| viewer.jump(25));
            window.draw(cx).clear(cx);
            view.update(cx, |viewer, _| {
                assert!(viewer.page_turn_hold.is_some());
                let text = &mut viewer.document.as_mut().unwrap().text;
                *text = Default::default();
            });
            window.draw(cx).clear(cx);
            view.update(cx, |viewer, _| {
                let text = &mut viewer.document.as_mut().unwrap().text;
                for read in 1..=4 {
                    if text.request(read, 25).is_some() {
                        text.receive(read, Some(PageData::Text(inventory_partial())));
                    }
                }
            });
            window.draw(cx).clear(cx);
            view.update(cx, |viewer, _| {
                assert!(viewer.page_turn_hold.is_some());
                let marks = viewer.search_marks();
                let text = &viewer.document.as_ref().unwrap().text;
                assert!(marks.iter().any(|mark| text.mark_quads(mark).is_some()));
                assert_eq!(viewer.painted_marks, 0, "no mark over the held page");
                deliver_tiles(viewer, &mut generation);
            });
            window.draw(cx).clear(cx);
            view.update(cx, |viewer, _| {
                assert!(viewer.page_turn_hold.is_none());
                assert_eq!(viewer.painted_marks, 1, "the mark comes with its page");
            });
        });

        // A turn away keeps the match on the picture that stays, until the search closes.
        cx.update(|window, cx| {
            view.update(cx, |viewer, _| viewer.jump(30));
            window.draw(cx).clear(cx);
            view.update(cx, |viewer, _| {
                assert!(viewer.page_turn_hold.is_some());
                let text = &viewer.document.as_ref().unwrap().text;
                let marks = viewer.search_marks();
                assert!(marks.iter().all(|mark| text.mark_quads(mark).is_none()));
                assert_eq!(viewer.painted_marks, 1, "the held page keeps its mark");
                viewer.tab.sidebar.as_mut().unwrap().found = None;
            });
            window.refresh();
            window.draw(cx).clear(cx);
            view.update(cx, |viewer, _| {
                assert!(viewer.page_turn_hold.is_some());
                assert_eq!(viewer.painted_marks, 0, "a closed search has no marks");
                deliver_tiles(viewer, &mut generation);
            });
            window.draw(cx).clear(cx);
            assert!(view.read(cx).page_turn_hold.is_none());
            view.update(cx, |viewer, _| viewer.jump(25));
            window.draw(cx).clear(cx);
            view.update(cx, |viewer, _| deliver_tiles(viewer, &mut generation));
            window.draw(cx).clear(cx);
        });

        // The completed turn left no timer behind to forget its frame.
        cx.executor().advance_clock(PAGE_TURN_HOLD_LIMIT * 2);
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert!(view.read(cx).last_complete_frame.is_some());
            view.update(cx, |viewer, _| viewer.jump(10));
            window.draw(cx).clear(cx);
        });
        cx.executor().advance_clock(PAGE_TURN_HOLD_LIMIT * 6 / 10);
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert!(view.read(cx).page_turn_hold.is_some());
            // A second turn keeps the first deadline.
            view.update(cx, |viewer, _| viewer.jump(11));
            window.draw(cx).clear(cx);
        });
        cx.executor().advance_clock(PAGE_TURN_HOLD_LIMIT / 2);
        cx.run_until_parked();
        view.update(cx, |viewer, cx| {
            assert!(viewer.page_turn_hold.is_none());
            let bounds = viewer.page_hitbox.as_ref().unwrap().bounds;
            let frame = viewer.prepare(bounds, 2.0, false, cx);
            assert!(!frame.held);
            assert_eq!(
                frame.shell_labels.first().map(|(_, label)| label.as_ref()),
                Some("11")
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn held_page_turn_keeps_previous_page_sticky_note_until_next_page_arrives(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let (dir, view, cx) = tab::tests::editable_tab("held-turn-sticky-note", cx);
        let mut generation = 1000;
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let document = viewer.document.as_mut().unwrap();
                let page_box = document.pages[0];
                document.pages = vec![page_box; 4];
                document.pages_generation = document.pages_generation.wrapping_add(1);
                let mut edits = viewer.edit_snapshot().unwrap().1;
                let mut note_p1 =
                    crate::pilot_edit::NoteDraft::sticky(0, page_box, [100., 120.], "#ffd400")
                        .unwrap();
                note_p1.text = "Page 1 note".into();
                edits.accept_sticky(note_p1).unwrap();
                let mut note_p2 =
                    crate::pilot_edit::NoteDraft::sticky(1, page_box, [100., 120.], "#ffd400")
                        .unwrap();
                note_p2.text = "Page 2 note".into();
                edits.accept_sticky(note_p2).unwrap();
                viewer.commit_edits(edits, cx);
                viewer.view_mode = layout::ViewMode::Single;
                viewer.continuous = false;
                viewer.zoom = Zoom::FitHeight;
                viewer.jump(1);
            });
            window.draw(cx).clear(cx);
            view.update(cx, |viewer, _| deliver_tiles(viewer, &mut generation));
            window.draw(cx).clear(cx);
            assert_eq!(view.read(cx).painted_annotation_pages, vec![1]);

            // Turn to page 2: while page 1 is held, page 1's sticky note must stay painted
            // (never vanishing for a frame and never showing page 2's note over page 1).
            view.update(cx, |viewer, _| viewer.jump(2));
            window.draw(cx).clear(cx);
            assert!(view.read(cx).page_turn_hold.is_some());
            assert_eq!(
                view.read(cx).painted_annotation_pages,
                vec![1],
                "held page must keep its sticky-note icon painted"
            );

            // Second draw during hold: still page 1's note, zero vanish frames.
            window.draw(cx).clear(cx);
            assert!(view.read(cx).page_turn_hold.is_some());
            assert_eq!(view.read(cx).painted_annotation_pages, vec![1]);

            // Deliver page 2's tiles: hold ends and page 2's note paints on the same frame.
            view.update(cx, |viewer, _| deliver_tiles(viewer, &mut generation));
            window.draw(cx).clear(cx);
            assert!(view.read(cx).page_turn_hold.is_none());
            assert_eq!(view.read(cx).painted_annotation_pages, vec![2]);
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn continuous_next_page_holds_until_whole_and_a_scroll_ends_the_hold(
        cx: &mut gpui::TestAppContext,
    ) {
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let document = viewer.document.as_mut().unwrap();
            document.pages = vec![document.pages[0]; 40];
            document.pages_generation = document.pages_generation.wrapping_add(1);
            viewer.continuous = true;
            viewer.zoom = Zoom::Manual(3.7);
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.)));
            let mut generation = 1;
            viewer.jump(34);
            viewer.prepare(bounds, 2.0, false, cx);
            deliver_tiles(viewer, &mut generation);
            let whole = viewer.prepare(bounds, 2.0, false, cx);
            assert!(!whole.images.is_empty());

            viewer.jump(35);
            let held = viewer.prepare(bounds, 2.0, false, cx);
            assert!(held.held && held.shell_labels.is_empty());
            assert_eq!(held.images.len(), whole.images.len());

            viewer.scroll_by(0.0, 100.0);
            let moved = viewer.prepare(bounds, 2.0, false, cx);
            assert!(!moved.held);
            assert!(viewer.page_turn_hold.is_none());
            // Nothing whole was on screen, so the next click holds nothing.
            viewer.jump(36);
            assert!(viewer.page_turn_hold.is_none());
        });
    }

    /// The pages, images and zoom a frame shows.
    type Shown = (Vec<Bounds<Pixels>>, Vec<(Bounds<Pixels>, usize)>, u32);

    /// What a frame shows, to tell the held picture from a new one.
    fn shown(frame: &Frame) -> Shown {
        (
            frame.pages.clone(),
            frame
                .images
                .iter()
                .map(|(bounds, image, _)| (*bounds, Arc::as_ptr(image) as usize))
                .collect(),
            frame.zoom.to_bits(),
        )
    }

    #[gpui::test]
    fn facing_zoom_and_horizontal_scroll_show_only_the_intersecting_pages(
        cx: &mut gpui::TestAppContext,
    ) {
        tab::tests::with_reader(cx, |v, _, cx| {
            let area = Bounds::new(point(px(0.), px(0.)), size(px(500.), px(900.)));
            v.viewport = (500., 900.);
            v.continuous = true;
            v.view_mode = layout::ViewMode::Facing;
            v.zoom = Zoom::Manual(1.25);
            v.jump(1);
            let mut generation = 1000;
            let mut render = |v: &mut Viewer, cx: &mut Context<Viewer>| {
                v.prepare(area, 1., false, cx);
                let doc = v.document.as_mut().unwrap();
                while let Some(key) = doc
                    .tiles
                    .next_request(generation, &v.ledger)
                    .or_else(|| doc.tiles.next_base_request(generation))
                {
                    doc.tiles.delivered(generation, true, &mut v.ledger);
                    let color = image::Rgba([key.page as u8, 0, 0, 255]);
                    let image = flat_picture(4, 4, color);
                    doc.tiles.uploaded(&key, image, &mut v.ledger);
                    generation += 1;
                }
                let frame = v.prepare(area, 1., false, cx);
                let keys = keys_of(&frame);
                v.retire_painted_tiles(&keys, cx);
                frame
            };
            let old = render(v, cx);
            assert!(!old.waiting && !old.images.is_empty());
            v.zoom_to(Zoom::Manual(1.), v.centre());
            assert_eq!(shown(&v.prepare(area, 1., false, cx)), shown(&old));
            let mut frame = render(v, cx);
            for (dx, pages) in [(0., [1, 3]), (536., [2, 4]), (-576., [1, 3])] {
                if dx > 0. {
                    // Start panning towards the other column while it is still
                    // outside the pane. Let the normal read-ahead finish here.
                    v.scroll_by(40., 0.);
                    render(v, cx);
                }
                if dx != 0. {
                    // Inspect the very first frame, before any new tile delivery.
                    v.scroll_by(dx, 0.);
                    frame = v.prepare(area, 1., false, cx);
                }
                assert_eq!(frame.zoom, 1.);
                assert!(
                    !frame.waiting && frame.shell_labels.is_empty(),
                    "dx={dx}, scroll={:?}, shown={:?}, ahead={:?}",
                    v.scroll,
                    shown(&frame),
                    v.ahead
                );
                for (y, page) in [(400., pages[0]), (860., pages[1])] {
                    for x in [1., 250., 499.] {
                        let at = point(px(x), px(y));
                        let (_, picture, _) = frame
                            .images
                            .iter()
                            .find(|(rect, _, _)| rect.contains(&at))
                            .expect("blank page");
                        assert_eq!(&picture.as_bytes(0).unwrap()[..4], &[page, 0, 0, 255]);
                    }
                }
            }
        });
    }

    #[gpui::test]
    fn facing_fractional_edges_plan_both_columns_at_the_same_zoom(cx: &mut gpui::TestAppContext) {
        for rtl in [false, true] {
            tab::tests::with_reader(cx, |v, _, cx| {
                v.viewport = (500.25, 500.25);
                v.scale_factor = 1.;
                v.continuous = true;
                v.view_mode = layout::ViewMode::Facing;
                v.right_to_left = Some(rtl);
                v.zoom = Zoom::Manual(1.);
                v.jump(1);
                v.clear_page_turn_hold();
                let geometry = v.layout(v.viewport, 1.);
                v.geometry = Some(geometry.clone());
                let (left, right) = if rtl { (2, 1) } else { (1, 2) };
                let l = geometry.page_rects[left - 1];
                let r = geometry.page_rects[right - 1];
                let viewport = v.viewport;
                for (x, expected) in [
                    (r.left - viewport.0 - 0.5, vec![left]),
                    // A logical gap of 0.1 still rounds into the last device pixel.
                    (r.left - viewport.0 - 0.1, vec![left, right]),
                    // A logical sliver on the left rounds out of the pane.
                    (l.left + l.width - 0.25, vec![right]),
                    (r.left - viewport.0 - 0.5, vec![left]),
                ] {
                    v.scroll = Scroll {
                        left: x,
                        top: l.top,
                        ..Scroll::default()
                    };
                    let placed = v.place(&geometry, 1.);
                    let mut actual: Vec<_> = placed.iter().map(|p| p.page).collect();
                    actual.sort_unstable();
                    let mut expected = expected;
                    expected.sort_unstable();
                    assert_eq!(actual, expected, "rtl={rtl}, x={x}");
                    assert!(v.plan(&placed, viewport, 1., false, false, cx));
                    let mut planned: Vec<_> = v.planned.iter().map(|k| k.page as usize).collect();
                    planned.sort_unstable();
                    planned.dedup();
                    assert_eq!(planned, expected);
                }

                // The vertical candidate range must also enclose a rounded edge.
                let next = geometry.page_rects[left + 1];
                v.scroll.left = next.left;
                v.scroll.top = next.top - viewport.1 - 0.1;
                assert!(v.place(&geometry, 1.).iter().any(|p| p.page == left + 2));
                v.scroll.top -= 0.4;
                assert!(!v.place(&geometry, 1.).iter().any(|p| p.page == left + 2));

                // Undrawable pages still occupy their visible rectangle.
                let size = crate::engine::DjvuPageSize {
                    width: 1200,
                    height: 1600,
                    dpi: 150,
                    rotation: 0,
                };
                let (mut djvu, _) = Djvu::new(crate::engine::DjvuDocument {
                    epoch: 1,
                    page_count: 2,
                    doc_type: "bundled".into(),
                    pages: vec![Some(size); 2],
                })
                .unwrap();
                djvu.refuse(right as u32);
                v.document.as_mut().unwrap().source = Source::Djvu(djvu);
                v.scroll.left = r.left - viewport.0 - 0.1;
                v.scroll.top = l.top;
                let placed = v.place(&geometry, 1.);
                let unavailable = placed.iter().find(|p| p.page == right).unwrap();
                assert!(v.key(unavailable, [0, 0, 1, 1]).is_none());
            });
        }
    }

    #[gpui::test]
    fn splitting_a_page_keeps_the_waiting_picture_inside_the_first_half(
        cx: &mut gpui::TestAppContext,
    ) {
        tab::tests::with_reader(cx, |viewer, _, cx| {
            viewer.zoom = Zoom::Manual(1.);
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(900.), px(700.)));
            viewer.prepare(bounds, 1., false, cx);
            viewer.seed_memory_test_tiles_for_test(&[], 0, cx);
            let before = viewer.prepare(bounds, 1., false, cx);
            assert!(!before.images.is_empty());

            // Split the first page vertically. The new reader has sizes but no pixels yet.
            let doc = viewer.document.as_mut().unwrap();
            let map = crate::history::pages::PageMap::split(doc.pages.len() as u32, &[0]).unwrap();
            doc.pages[0].view_box[2] /= 2.;
            doc.pages.insert(1, doc.pages[0]);
            doc.pages_generation += 1;
            doc.id += 1;
            doc.revision = Arc::from("split");
            let old = std::mem::take(&mut doc.tiles);
            doc.tiles
                .adopt_stand_ins(old, doc.id, Some(&map), doc.pages.len(), &mut viewer.ledger);
            let frame = viewer.prepare(bounds, 1., false, cx);
            let paper = frame.pages[0];
            assert!(paper.size.width < before.pages[0].size.width);
            assert!(!frame.images.is_empty(), "blank while the split page loads");
            for (image, _, _) in frame.images {
                assert!(
                    image.right() <= paper.right(),
                    "{image:?} outside {paper:?}"
                );
            }
        });
    }

    #[gpui::test]
    fn a_zoom_command_keeps_the_old_picture_and_its_marks_until_the_new_one_is_whole(
        cx: &mut gpui::TestAppContext,
    ) {
        type Change = fn(&mut Viewer, &mut Context<Viewer>);
        let changes: [(&str, bool, Change); 5] = [
            ("fit width", true, |viewer, _| {
                viewer.zoom_to(Zoom::FitWidth, viewer.centre())
            }),
            ("zoom field", true, |viewer, _| {
                viewer.zoom_to(Zoom::Manual(3.0), viewer.centre())
            }),
            ("wheel notch", true, |viewer, cx| {
                viewer.zoom_by(1.5, point(px(600.), px(400.)), Duration::ZERO, cx)
            }),
            ("area", true, |viewer, _| {
                assert!(viewer.zoom_to_area(point(px(500.), px(300.)), point(px(700.), px(400.))));
            }),
            ("facing", false, |viewer, _| {
                viewer.set_view_mode(layout::ViewMode::Facing)
            }),
        ];
        for (name, interactive, change) in changes {
            tab::tests::with_reader(cx, |viewer, _, cx| {
                let document = viewer.document.as_mut().unwrap();
                document.pages = vec![document.pages[0]; 40];
                document.pages_generation = document.pages_generation.wrapping_add(1);
                viewer.continuous = true;
                viewer.zoom = Zoom::FitHeight;
                let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.)));
                let mut generation = 1;
                viewer.jump(4);
                viewer.prepare(bounds, 2.0, false, cx);
                deliver_tiles(viewer, &mut generation);
                let old = shown(&viewer.prepare(bounds, 2.0, false, cx));
                let place = |viewer: &Viewer| {
                    let text = &viewer.document.as_ref().unwrap().text;
                    let place = text.placement(4).unwrap();
                    (place.matrix, place.bounds)
                };
                let old_place = place(viewer);

                change(viewer, cx);
                // Deliver tiles in arbitrary (reverse) order: the old sharp
                // picture stays at its exact physical bounds until every new tile lands.
                let mut pending = Vec::new();
                loop {
                    let frame = viewer.prepare(bounds, 2.0, false, cx);
                    assert_eq!(
                        frame.held, !interactive,
                        "{name}: interactive={interactive}"
                    );
                    assert_eq!(shown(&frame), old, "{name}");
                    if interactive {
                        assert_eq!(place(viewer), old_place, "{name}");
                    }
                    let tiles = &mut viewer.document.as_mut().unwrap().tiles;
                    while let Some(key) = tiles.next_visible_request(generation, &viewer.ledger) {
                        pending.push((generation, key));
                        generation += 1;
                    }
                    let Some((req_gen, key)) = pending.pop() else {
                        break;
                    };
                    tiles.delivered(req_gen, true, &mut viewer.ledger);
                    tiles.uploaded(
                        &key,
                        page_picture(image::RgbaImage::new(4, 4)).unwrap(),
                        &mut viewer.ledger,
                    );
                    if tiles.all_ready(&viewer.planned) {
                        break;
                    }
                }
                let new = viewer.prepare(bounds, 2.0, false, cx);
                assert!(viewer.page_turn_hold.is_none(), "{name}");
                assert_ne!(shown(&new), old, "{name}");
                assert_ne!(place(viewer), old_place, "{name}");
                let probe = viewer.planned[0].clone();
                assert!(
                    new.images
                        .iter()
                        .all(|(_, _, key)| key.as_ref().unwrap().scale == probe.scale),
                    "{name}: only the sharp picture replaces the old one"
                );

                viewer.set_continuous(false);
                let ready = viewer.prepare(bounds, 2.0, false, cx);
                assert!(
                    ready.images.iter().all(|(_, _, key)| key.is_some()),
                    "{name}: a view sharp in memory swaps at once"
                );
                assert!(viewer.page_turn_hold.is_none(), "{name}");
            });
        }
    }

    #[gpui::test]
    fn a_jump_on_the_same_page_keeps_the_picture_until_the_new_place_is_whole(
        cx: &mut gpui::TestAppContext,
    ) {
        type Jump = fn(&mut Viewer, &mut Context<Viewer>);
        let jumps: [(&str, Jump); 2] = [
            ("destination", |viewer, cx| {
                viewer.jump_to_page_fraction(1, 0.9, cx)
            }),
            ("search match", |viewer, cx| viewer.select_match(0, cx)),
        ];
        for (name, jump) in jumps {
            for continuous in [false, true] {
                tab::tests::with_reader(cx, |viewer, window, cx| {
                    let name = format!("{name}, continuous {continuous}");
                    viewer.view_mode = layout::ViewMode::Single;
                    viewer.continuous = continuous;
                    viewer.zoom = Zoom::Manual(6.0);
                    viewer.document.as_mut().unwrap().text =
                        crate::selection::tests::linked_page(json!([]));
                    viewer.toggle_sidebar(window, cx);
                    viewer.run_search("", cx);
                    let found = viewer.found_mut().unwrap();
                    found.query.text = "A".into();
                    let mut hit = find::tests::hit(1, 0, 0, "A");
                    hit.excerpt.after = "😀".into();
                    found.results.push(hit);
                    let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.)));
                    let mut generation = 1;
                    viewer.prepare(bounds, 2.0, false, cx);
                    viewer.jump_to_page_fraction(1, 0.6, cx);
                    viewer.prepare(bounds, 2.0, false, cx);
                    deliver_tiles(viewer, &mut generation);
                    let old = shown(&viewer.prepare(bounds, 2.0, false, cx));
                    assert!(viewer.page_turn_hold.is_none(), "{name}");
                    let before = viewer.scroll;

                    jump(viewer, cx);
                    let frame = viewer.prepare(bounds, 2.0, false, cx);
                    let landing = viewer.scroll;
                    assert_ne!(landing, before, "{name}");
                    assert!(viewer.page_turn_hold.is_some(), "{name}");
                    assert!(!frame.held, "{name}: marks belong to the held picture");
                    assert_eq!(shown(&frame), old, "{name}");
                    deliver_tiles(viewer, &mut generation);
                    let new = viewer.prepare(bounds, 2.0, false, cx);
                    assert!(viewer.page_turn_hold.is_none(), "{name}");
                    assert_ne!(shown(&new), old, "{name}");
                    assert_eq!(viewer.scroll, landing, "{name}: the picture moved twice");
                    assert!(viewer.mark_to_reveal(cx).is_none(), "{name}");
                    if !continuous && name.starts_with("search") {
                        // Select A again while the cold B still holds A's text and picture.
                        let hit = find::tests::hit(3, 1, 0, "A");
                        viewer.found_mut().unwrap().results.push(hit);
                        viewer.select_match(1, cx);
                        assert_eq!(viewer.page, 3);
                        assert!(viewer.page_turn_hold.is_some());
                        viewer.select_match(0, cx);
                        assert_eq!(viewer.page, 1);
                        assert_eq!(shown(&viewer.prepare(bounds, 2., false, cx)), shown(&new));
                    }
                });
            }
        }
    }

    #[gpui::test]
    fn a_press_on_the_picture_a_zoom_keeps_works_there_and_does_not_jump(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::Modifiers;
        const ID: &str = "evb-shape:square";
        for case in ["link", "selection", "annotation", "area", "pan", "lost"] {
            let (dir, view, cx) = tab::tests::editable_tab("held-press", cx);
            let mut generation = 1000;
            let draw = |cx: &mut gpui::VisualTestContext| {
                cx.update(|window, cx| window.draw(cx).clear(cx));
            };
            view.update(cx, |viewer, cx| {
                viewer.zoom = Zoom::Manual(1.0);
                let document = viewer.document.as_mut().unwrap();
                let link = json!([{"subtype":"Link","id":"a",
                    "rect":[100,680,150,720],"dest":[1]}]);
                let links = if case == "link" { link } else { json!([]) };
                document.text = crate::selection::tests::linked_page(links);
                if case == "annotation" {
                    let entity = serde_json::from_value(json!({
                        "kind":"shape", "identity":{"id":ID,"pdfRef":"15 0 R"}, "pageIndex":0,
                        "revision":1,"persistedRevision":1,"deleted":false,"tool":"rectangle",
                        "rect":{"left":0.1,"top":0.1,"width":0.2,"height":0.2},
                        "strokeColor":"#ff0000","strokeWidth":2,"fill":null,"opacity":1
                    }))
                    .unwrap();
                    let (_, mut edits) = viewer.edit_snapshot().unwrap();
                    edits.import(vec![entity], "rev-1").unwrap();
                    viewer.commit_edits(edits, cx);
                }
                viewer.area = (case == "area").then_some(Action::ZoomToArea);
                viewer.hand = case == "pan";
                cx.notify();
            });
            draw(cx);
            cx.update(|_, cx| view.update(cx, |viewer, _| deliver_tiles(viewer, &mut generation)));
            draw(cx);
            let place = |cx: &gpui::VisualTestContext| {
                cx.read(|cx| {
                    let text = &view.read(cx).document.as_ref().unwrap().text;
                    text.placement(1).unwrap()
                })
            };
            let old = place(cx);
            view.update(cx, |viewer, cx| {
                let at = viewer.page_hitbox.as_ref().unwrap().bounds.center();
                viewer.zoom_by(1.5, at, Duration::ZERO, cx);
            });
            draw(cx);
            assert_eq!(place(cx).matrix, old.matrix, "{case}: the zoom is held");

            let [a, _, _, d, x, y] = old.matrix;
            let on_page = |u: f64, v: f64| point(px((a * u + x) as f32), px((d * v + y) as f32));
            let (start, end) = match case {
                "annotation" => {
                    let size = old.bounds.size;
                    let start = old.bounds.origin + point(size.width * 0.1, size.height * 0.2);
                    (start, start + point(size.width * 0.2, size.height * 0.1))
                }
                "link" => (on_page(110., 700.), on_page(110., 700.)),
                "area" => (on_page(110., 700.), on_page(210., 600.)),
                "pan" => (on_page(110., 700.), on_page(110., 730.)),
                _ => (on_page(110., 700.), on_page(130., 700.)),
            };
            let left = MouseButton::Left;
            cx.simulate_mouse_down(start, left, Modifiers::none());
            // The sharp picture and the limit both arrive while the button is down.
            view.update(cx, |viewer, cx| {
                deliver_tiles(viewer, &mut generation);
                cx.notify();
            });
            draw(cx);
            cx.executor().advance_clock(Duration::from_secs(2));
            cx.run_until_parked();
            draw(cx);
            assert_eq!(place(cx).matrix, old.matrix, "{case}: nothing moves");
            let scroll = cx.read(|cx| view.read(cx).scroll);
            if case == "lost" {
                cx.simulate_mouse_move(end, None, Modifiers::none());
            } else {
                cx.simulate_mouse_move(end, left, Modifiers::none());
                if case == "pan" {
                    cx.read(|cx| {
                        let viewer = view.read(cx);
                        assert!(viewer.page_turn_hold.is_none(), "a pan moves the new view");
                        let moved = viewer.scroll.top - scroll.top;
                        let dragged = f64::from(f32::from(start.y - end.y));
                        assert!((moved - dragged).abs() < 0.01, "{moved} {dragged}");
                    });
                } else {
                    assert_eq!(place(cx).matrix, old.matrix, "{case}: nor on a move");
                }
                cx.simulate_mouse_up(end, left, Modifiers::none());
            }
            cx.read(|cx| {
                let viewer = view.read(cx);
                let text = &viewer.document.as_ref().unwrap().text;
                match case {
                    "link" => assert_eq!(viewer.page, 2),
                    "selection" => assert!(text.has_selection()),
                    "annotation" => {
                        let (_, edits) = viewer.edit_snapshot().unwrap();
                        let entity = edits.live().find(|e| e.identity.id == ID).unwrap();
                        let rect = crate::pilot_edit::kinds::bounds(entity).unwrap();
                        assert!((rect.left - 0.3).abs() < 0.005, "{rect:?}");
                        assert!((rect.top - 0.2).abs() < 0.005, "{rect:?}");
                    }
                    _ => {}
                }
            });
            cx.update(|_, cx| view.update(cx, |viewer, _| deliver_tiles(viewer, &mut generation)));
            draw(cx);
            cx.update(|_, cx| view.update(cx, |viewer, _| deliver_tiles(viewer, &mut generation)));
            draw(cx);
            cx.read(|cx| {
                assert!(view.read(cx).page_turn_hold.is_none(), "{case}: swapped");
            });
            if case == "area" {
                // The middle of the drawn area is the middle of the view.
                let new = place(cx);
                let [a, _, _, d, x, y] = new.matrix;
                let centre =
                    cx.read(|cx| view.read(cx).page_hitbox.as_ref().unwrap().bounds.center());
                let at = point(px((a * 160. + x) as f32), px((d * 650. + y) as f32));
                assert!(f32::from(at.x - centre.x).abs() < 3., "{at:?} {centre:?}");
                assert!(f32::from(at.y - centre.y).abs() < 3., "{at:?} {centre:?}");
            } else if case != "link" {
                assert_ne!(place(cx).matrix, old.matrix, "{case}");
            }
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[gpui::test]
    fn a_zoom_series_holds_the_sharp_picture_past_two_seconds(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = tab::tests::editable_tab("held-zoom", cx);
        let mut generation = 1000;
        cx.update(|window, cx| {
            view.update(cx, |viewer, _| viewer.zoom = Zoom::Manual(1.0));
            window.draw(cx).clear(cx);
            view.update(cx, |viewer, _| deliver_tiles(viewer, &mut generation));
            window.draw(cx).clear(cx);
        });
        let old = view.update(cx, |viewer, cx| {
            let bounds = viewer.page_hitbox.as_ref().unwrap().bounds;
            shown(&viewer.prepare(bounds, viewer.scale_factor, false, cx))
        });
        let zoom = |factor: f64, grace: Duration, cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    let at = viewer.page_hitbox.as_ref().unwrap().bounds.center();
                    viewer.zoom_by(factor, at, grace, cx);
                });
                window.draw(cx).clear(cx);
                let bounds = view.read(cx).page_hitbox.as_ref().unwrap().bounds;
                let sf = view.read(cx).scale_factor;
                let frame = view.update(cx, |viewer, cx| viewer.prepare(bounds, sf, false, cx));
                (view.read(cx).page_turn_hold.is_some(), shown(&frame))
            })
        };
        let (holding, frame) = zoom(1.2, Duration::ZERO, cx);
        assert!(holding);
        assert_eq!(frame, old);
        // Past 2 seconds: never expires into a stretched stand-in.
        cx.executor().advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
        let (holding, frame) = zoom(1.2, Duration::ZERO, cx);
        assert!(holding, "zoom hold stays sharp past 2 seconds");
        assert_eq!(frame, old);
        assert_eq!(cx.read(|cx| view.read(cx).zoom_label()), "144%");
        cx.update(|window, cx| {
            view.update(cx, |viewer, _| deliver_tiles(viewer, &mut generation));
            window.draw(cx).clear(cx);
        });
        assert!(cx.read(|cx| view.read(cx).page_turn_hold.is_none()));

        let _ = std::fs::remove_dir_all(dir);
    }

    /// The view that a zoom step holds keeps its graphics copies while it is shown, and only then.
    #[gpui::test]
    fn a_held_zoom_keeps_the_graphics_copies_it_shows(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = tab::tests::editable_tab("zoom-copies", cx);
        let mut generation = 1000;
        let draw = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
            cx.read(|cx| {
                let viewer = view.read(cx);
                (viewer.ledger.gpu(), viewer.page_turn_hold.is_some())
            })
        };
        view.update(cx, |viewer, _| viewer.zoom = Zoom::Manual(1.0));
        draw(cx);
        view.update(cx, |viewer, _| deliver_tiles(viewer, &mut generation));
        let bytes = |viewer: &Viewer| viewer.planned.iter().map(TileKey::bytes).sum::<u64>();
        let sharp = draw(cx);
        let (old, size) = cx.read(|cx| (view.read(cx).planned.clone(), bytes(view.read(cx))));
        assert_eq!(sharp, (size, false));
        view.update(cx, |viewer, cx| {
            let at = viewer.page_hitbox.as_ref().unwrap().bounds.center();
            viewer.zoom_by(1.2, at, Duration::ZERO, cx);
        });
        for _ in 0..5 {
            assert_eq!(draw(cx), (size, true));
        }
        view.update(cx, |viewer, _| deliver_tiles(viewer, &mut generation));
        for _ in 0..4 {
            draw(cx);
        }
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert_eq!(viewer.ledger.gpu(), bytes(viewer));
            assert!(viewer.document.as_ref().unwrap().tiles.all_ready(&old));
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_zoom_switches_atomically_without_a_stretched_fade(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = tab::tests::editable_tab("sharpen-fade", cx);
        let mut generation = 1000;
        let draw = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                view.update(cx, |viewer, cx| {
                    let bounds = viewer.page_hitbox.as_ref().unwrap().bounds;
                    let frame = viewer.prepare(bounds, viewer.scale_factor, false, cx);
                    shown(&frame)
                })
            })
        };
        let pinch = |cx: &mut gpui::VisualTestContext| {
            view.update(cx, |viewer, cx| {
                let at = viewer.page_hitbox.as_ref().unwrap().bounds.center();
                viewer.zoom_by(1.213, at, ZOOM_GRACE, cx);
                viewer.cancel_pending_zoom_for_scroll();
            });
        };
        view.update(cx, |viewer, _| viewer.zoom = Zoom::Manual(1.0));
        draw(cx);
        view.update(cx, |viewer, _| deliver_tiles(viewer, &mut generation));
        let before = draw(cx);

        pinch(cx);
        let during = draw(cx);
        assert_ne!(during, before);
        // The held tiles follow the exact pinch even when the page size rounds.
        for (old, id) in &before.1 {
            let (new, _) = during.1.iter().find(|(_, shown)| shown == id).unwrap();
            assert!((f32::from(new.size.width) - f32::from(old.size.width) * 1.213).abs() < 0.01);
            assert!((f32::from(new.size.height) - f32::from(old.size.height) * 1.213).abs() < 0.01);
        }
        view.update(cx, |viewer, _| deliver_tiles(viewer, &mut generation));
        let after = draw(cx);
        assert_eq!(after.0, during.0);
        assert_ne!(after.1, during.1);
        // Settled view asks for no extra animation frames once drained.
        for _ in 0..3 {
            cx.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        }
        cx.update(|window, cx| assert_eq!(window.simulate_next_frame(cx), 0));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn zoom_hold_leases_release_once_on_cancel_close_rotation_edit_and_monitor_change(
        cx: &mut gpui::TestAppContext,
    ) {
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.)));
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let mut generation = 1;
            viewer.zoom = Zoom::Manual(1.0);
            viewer.prepare(bounds, 2.0, false, cx);
            deliver_tiles(viewer, &mut generation);
            let frame = viewer.prepare(bounds, 2.0, false, cx);
            let keys = keys_of(&frame);
            viewer.retire_painted_tiles(&keys, cx);
            let baseline_used = viewer.ledger.used();
            assert!(baseline_used > 0);
            let old_1x = shown(&frame);

            // 1. Escape cancel restores shown zoom without redrawing already-cached tiles.
            viewer.zoom_to(Zoom::Manual(2.0), viewer.centre());
            let during = viewer.prepare(bounds, 2.0, false, cx);
            assert_eq!(shown(&during), old_1x);
            assert_eq!(viewer.zoom_label(), "200%");
            assert!(viewer.restore_zoom_hold(false, None));
            assert_eq!(viewer.zoom, Zoom::Manual(1.0));
            assert!(viewer.page_turn_hold.is_none());
            let after_cancel = viewer.prepare(bounds, 2.0, false, cx);
            assert_eq!(shown(&after_cancel), old_1x);
            assert!(
                viewer
                    .document
                    .as_mut()
                    .unwrap()
                    .tiles
                    .next_visible_request(9999, &viewer.ledger)
                    .is_none(),
                "cancel reuses already-cached 100% tiles without redraw"
            );

            // 2. Rotation ends the zoom hold immediately (demotes to non-interactive bounded turn).
            viewer.zoom_to(Zoom::Manual(2.0), viewer.centre());
            viewer.prepare(bounds, 2.0, false, cx);
            assert!(viewer.zoom_hold_before().is_some());
            viewer.rotate(1);
            assert!(
                viewer.zoom_hold_before().is_none(),
                "rotation ends zoom hold"
            );
            assert!(
                viewer
                    .page_turn_hold
                    .as_ref()
                    .is_some_and(|h| !h.interactive()),
                "rotation keeps only a non-interactive bounded hold"
            );
            deliver_tiles(viewer, &mut generation);
            viewer.prepare(bounds, 2.0, false, cx);
            viewer.rotate(3);
            deliver_tiles(viewer, &mut generation);
            let frame = viewer.prepare(bounds, 2.0, false, cx);
            let keys = keys_of(&frame);
            viewer.retire_painted_tiles(&keys, cx);

            // 3. Edit ends the zoom hold immediately when no drag press is held.
            viewer.zoom_to(Zoom::Manual(1.5), viewer.centre());
            viewer.prepare(bounds, 2.0, false, cx);
            assert!(viewer.page_turn_hold.is_some());
            let (_, edits) = viewer.edit_snapshot().unwrap();
            assert!(viewer.commit_edits(edits, cx));
            assert!(viewer.page_turn_hold.is_none(), "edit ends zoom hold");
            deliver_tiles(viewer, &mut generation);
            let frame = viewer.prepare(bounds, 2.0, false, cx);
            let keys = keys_of(&frame);
            viewer.retire_painted_tiles(&keys, cx);

            // 4. Monitor scale change (2.0 -> 1.0) holds exact physical device pixels
            // (logical size doubles so device pixels stay 1:1) and releases old leases once.
            viewer.zoom_to(Zoom::Manual(1.0), viewer.centre());
            viewer.prepare(bounds, 2.0, false, cx);
            deliver_tiles(viewer, &mut generation);
            let at_2x = viewer.prepare(bounds, 2.0, false, cx);
            let keys_2x = keys_of(&at_2x);
            assert!(keys_2x.iter().all(|key| key.exact_placement));
            viewer
                .document
                .as_mut()
                .unwrap()
                .tiles
                .retire_other_scales(&mut viewer.ledger);
            for _ in 0..3 {
                viewer.retire_painted_tiles(&keys_2x, cx);
            }
            let w_2x_logical = f32::from(at_2x.pages[0].size.width);
            let bytes_2x: u64 = keys_2x.iter().map(|k| k.bytes() * 2).sum();
            assert!(bytes_2x > 0);

            let during_1x = viewer.prepare(bounds, 1.0, false, cx);
            assert!(viewer.page_turn_hold.is_some());
            let w_1x_logical = f32::from(during_1x.pages[0].size.width);
            assert!(
                (w_1x_logical * 1.0 - w_2x_logical * 2.0).abs() < 1.0,
                "monitor move preserves exact physical device-pixel width: {w_1x_logical} vs {}",
                w_2x_logical * 2.0
            );
            for key in &keys_2x {
                assert!(
                    viewer.document.as_ref().unwrap().tiles.image(key).is_some(),
                    "held 2x tile stays live with its lease during monitor change"
                );
            }
            deliver_tiles(viewer, &mut generation);
            let used_during_hold = viewer.ledger.used();
            let settled_1x = viewer.prepare(bounds, 1.0, false, cx);
            assert!(viewer.page_turn_hold.is_none());
            let keys_1x = keys_of(&settled_1x);
            assert!(keys_1x.iter().all(|key| !key.exact_placement));
            let bytes_1x_gpu: u64 = keys_1x.iter().map(TileKey::bytes).sum();
            for _ in 0..3 {
                viewer.retire_painted_tiles(&keys_1x, cx);
            }
            let used_after_drain = viewer.ledger.used();
            for key in &keys_2x {
                assert!(
                    viewer.document.as_ref().unwrap().tiles.image(key).is_none(),
                    "old monitor tile retired after switch"
                );
            }
            assert_eq!(
                used_during_hold + bytes_1x_gpu - used_after_drain,
                bytes_2x,
                "old monitor CPU+GPU leases released exactly once on switch"
            );

            // 5. Closing releases every held lease cleanly.
            viewer.zoom_to(Zoom::Manual(2.0), viewer.centre());
            viewer.prepare(bounds, 1.0, false, cx);
            assert!(viewer.page_turn_hold.is_some());
            viewer.close_session(cx);
            for _ in 0..3 {
                viewer.retire_painted_tiles(&[], cx);
            }
            assert!(viewer.page_turn_hold.is_none());
            assert_eq!(viewer.ledger.used(), 0, "close releases all leases");
        });
    }

    #[gpui::test]
    fn zoom_memory_limit_keeps_old_sharp_zoom_until_the_next_zoom(cx: &mut gpui::TestAppContext) {
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.)));
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let mut generation = 1;
            // Release any initial leases before installing a shared test pool.
            viewer
                .document
                .as_mut()
                .unwrap()
                .tiles
                .close(&mut viewer.ledger);
            for _ in 0..3 {
                viewer.retire_painted_tiles(&[], cx);
            }
            let pool = crate::ledger::Pool::new(crate::ledger::Policy::CONSTRAINED);
            viewer.ledger = pool.join();
            let mut other_window = pool.join();

            viewer.zoom = Zoom::Manual(1.0);
            viewer.prepare(bounds, 2.0, false, cx);
            deliver_tiles(viewer, &mut generation);
            let frame = viewer.prepare(bounds, 2.0, false, cx);
            let keys = keys_of(&frame);
            viewer.retire_painted_tiles(&keys, cx);
            let old_1x = shown(&frame);

            // Occupy the remaining pool with another window so 1.0x + 4.0x cannot coexist.
            let hog_bytes = pool
                .policy()
                .pool_bytes()
                .saturating_sub(viewer.ledger.used() + 1024);
            let hog = other_window.reserve_required(hog_bytes);

            // Zooming to 4.0x cannot coexist -> rolls back to sharp 1.0x, and notifies.
            viewer.zoom_to(Zoom::Manual(4.0), viewer.centre());
            let rolled = viewer.prepare(bounds, 2.0, false, cx);
            assert_eq!(viewer.zoom, Zoom::Manual(1.0));
            assert!(viewer.page_turn_hold.is_none());
            assert_eq!(shown(&rolled), old_1x);
            assert_eq!(
                viewer.editor.feedback_state().map(|n| n.key()),
                Some("zoom.memoryLimited")
            );
            // Zoom again once the other window releases its memory.
            other_window.release(hog);
            drop(other_window);
            viewer.zoom_to(Zoom::Manual(4.0), viewer.centre());
            assert_eq!(viewer.zoom, Zoom::Manual(4.0));
            assert!(viewer.editor.feedback_state().is_none());
            let during = viewer.prepare(bounds, 2.0, false, cx);
            assert_eq!(shown(&during), old_1x);
            deliver_tiles(viewer, &mut generation);
            let settled = viewer.prepare(bounds, 2.0, false, cx);
            assert!(viewer.page_turn_hold.is_none());
            assert_ne!(shown(&settled), old_1x);
        });
    }

    #[gpui::test]
    fn refused_pinch_publishes_the_restored_zoom_and_notice_without_more_input(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = tab::tests::editable_tab("refused-pinch", cx);
        view.update(cx, |v, cx| {
            deliver_tiles(v, &mut 1000);
            cx.notify();
        });
        let (before, pool) = cx.read(|cx| {
            let v = view.read(cx);
            (v.zoom_label(), v.ledger.pool().clone())
        });
        let mut other = pool.join();
        let lease = other.reserve_required(pool.policy().pool_bytes());

        // Read the same output as the toolbar and notice stack on viewer changes.
        let shown = std::rc::Rc::new(std::cell::RefCell::new(None));
        let _subscription = cx.update(|_, cx| {
            let shown = shown.clone();
            cx.observe(&view, move |view, cx| {
                let v = view.read(cx);
                let notices = v.notice_toasts("test", &view, cx);
                *shown.borrow_mut() = Some((v.zoom_label(), notices));
            })
        });
        view.update(cx, |v, cx| {
            let position = v.page_hitbox.as_ref().unwrap().bounds.center();
            v.on_pinch(
                &PinchEvent {
                    position,
                    delta: 1.,
                    modifiers: Default::default(),
                    phase: gpui::TouchPhase::Moved,
                },
                None,
                cx,
            );
        });
        {
            let output = shown.borrow();
            let (label, notices) = output.as_ref().unwrap();
            assert_eq!(label, &before);
            assert!(
                notices
                    .iter()
                    .any(|n| n.title.as_ref() == Strings::new(0).text("zoom.memoryLimited"))
            );
        }
        other.release(lease);

        // The rest of the gesture asks for no more, whether it comes as a pinch or as a wheel.
        let mut wheel = |by: f32| {
            view.update(cx, |v, cx| {
                let event = ScrollEvent {
                    position: v.page_hitbox.as_ref().unwrap().bounds.center(),
                    delta: gpui::ScrollDelta::Pixels(point(px(0.), px(by))),
                    modifiers: gpui::Modifiers {
                        platform: true,
                        ..Default::default()
                    },
                    touch_phase: gpui::TouchPhase::Moved,
                    ..Default::default()
                };
                let before = v.zoom;
                v.hear(&event, cx);
                v.zoom != before
            })
        };
        assert!(!wheel(40.), "zooms in again during the refused gesture");
        assert!(wheel(-40.), "the other direction works at once");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn pinch_follows_each_packet_at_the_anchor_and_settles_on_exact_target(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = tab::tests::editable_tab("pinch-sched", cx);
        let mut generation = 1000;
        let bounds = cx.update(|window, cx| {
            view.update(cx, |viewer, _| viewer.zoom = Zoom::Manual(1.0));
            window.draw(cx).clear(cx);
            view.update(cx, |viewer, _| deliver_tiles(viewer, &mut generation));
            window.draw(cx).clear(cx);
            view.read(cx).page_hitbox.as_ref().unwrap().bounds
        });
        let sf = cx.read(|cx| view.read(cx).scale_factor);
        let focus_pt = point(
            bounds.origin.x + bounds.size.width * 0.35,
            bounds.origin.y + bounds.size.height * 0.40,
        );
        let initial_anchor = cx.read(|cx| {
            let v = view.read(cx);
            let g = v.geometry.as_ref().unwrap();
            let ptr = (
                f64::from(f32::from(focus_pt.x) - v.origin.0),
                f64::from(f32::from(focus_pt.y) - v.origin.1),
            );
            g.anchor_from_scroll(
                v.scroll,
                (
                    ptr.0 / g.viewport_width.max(1.0),
                    ptr.1 / g.viewport_height.max(1.0),
                ),
            )
        });

        let exact_target = 2.13_f64;
        view.update(cx, |v, cx| {
            let mut target = 1.;
            for factor in [1.3, 1.3, 0.8, exact_target / (1.69 * 0.8)] {
                v.zoom_by(factor, focus_pt, ZOOM_GRACE, cx);
                target *= factor;
                let frame = v.prepare(bounds, sf, false, cx);
                assert!((f64::from(frame.zoom) - target).abs() < 1e-4);
                assert_eq!(v.zoom_percent(), (target * 100.).round() as i64);
                assert!(!frame.images.is_empty());
            let g = v.geometry.as_ref().unwrap();
            let ptr = (
                f64::from(f32::from(focus_pt.x) - v.origin.0),
                f64::from(f32::from(focus_pt.y) - v.origin.1),
            );
            let final_anchor = g.anchor_from_scroll(
                v.scroll,
                (
                    ptr.0 / g.viewport_width.max(1.0),
                    ptr.1 / g.viewport_height.max(1.0),
                ),
            );
            assert_eq!(final_anchor.page, initial_anchor.page);
            assert!(
                (final_anchor.page_x_fraction - initial_anchor.page_x_fraction).abs() < 0.01
                    && (final_anchor.page_y_fraction - initial_anchor.page_y_fraction).abs()
                        < 0.01,
                "pointer anchor stays locked to shown picture: {final_anchor:?} vs {initial_anchor:?}"
            );
            }
        });
        cx.executor()
            .advance_clock(ZOOM_GRACE + Duration::from_millis(5));
        cx.run_until_parked();
        view.update(cx, |v, cx| {
            v.prepare(bounds, sf, false, cx);
            deliver_tiles(v, &mut generation);
            let settled = v.prepare(bounds, sf, false, cx);
            assert!(v.page_turn_hold.is_none());
            assert!(
                (f64::from(settled.zoom) - exact_target).abs() < 1e-3,
                "final zoom is exact target {exact_target}, got {}",
                settled.zoom
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn fit_width_resize_holds_sharp_picture_and_unchanged_zoom_resize_does_not_redraw(
        cx: &mut gpui::TestAppContext,
    ) {
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let mut generation = 1;
            let narrow = Bounds::new(point(px(200.), px(0.)), size(px(900.), px(800.)));
            viewer.zoom = Zoom::FitWidth;
            viewer.prepare(narrow, 2.0, false, cx);
            deliver_tiles(viewer, &mut generation);
            let at_narrow = viewer.prepare(narrow, 2.0, false, cx);
            let old_img = Arc::as_ptr(&at_narrow.images[0].1) as usize;

            // Closing Search changes both the origin and fit. Neither moves ahead of the other.
            let wide = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.)));
            let during = viewer.prepare(wide, 2.0, false, cx);
            assert!(viewer.page_turn_hold.is_some());
            assert!(during.shell_labels.is_empty());
            assert_eq!(Arc::as_ptr(&during.images[0].1) as usize, old_img);
            assert_eq!(during.pages, at_narrow.pages);
            assert_eq!(during.images[0].0, at_narrow.images[0].0);

            deliver_tiles(viewer, &mut generation);
            let at_wide = viewer.prepare(wide, 2.0, false, cx);
            assert!(viewer.page_turn_hold.is_none());
            assert_ne!(Arc::as_ptr(&at_wide.images[0].1) as usize, old_img);

            // Height-only resize in FitWidth keeps zoom unchanged -> zero tile re-requests.
            let shorter = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(600.)));
            viewer.prepare(shorter, 2.0, false, cx);
            assert!(
                viewer
                    .document
                    .as_mut()
                    .unwrap()
                    .tiles
                    .next_visible_request(9991, &viewer.ledger)
                    .is_none(),
                "FitWidth height-only resize must not redraw already-correct pixels"
            );

            // Manual zoom resize (both width and height) keeps zoom unchanged -> zero re-requests.
            viewer.zoom = Zoom::Manual(1.0);
            viewer.prepare(wide, 2.0, false, cx);
            deliver_tiles(viewer, &mut generation);
            viewer.prepare(wide, 2.0, false, cx);
            let smaller = Bounds::new(point(px(0.), px(0.)), size(px(800.), px(600.)));
            viewer.prepare(smaller, 2.0, false, cx);
            assert!(
                viewer
                    .document
                    .as_mut()
                    .unwrap()
                    .tiles
                    .next_visible_request(9992, &viewer.ledger)
                    .is_none(),
                "Manual zoom resize must not redraw already-correct pixels"
            );
        });
    }

    #[gpui::test]
    fn dot559_1_same_page_jump_at_high_zoom_under_tight_memory_does_not_recurse(
        cx: &mut gpui::TestAppContext,
    ) {
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let pool = viewer.ledger.pool().clone();
            let mut other = pool.join();
            let mut generation = 1;
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.)));
            viewer.view_mode = layout::ViewMode::Single;
            viewer.continuous = false;
            viewer.zoom = Zoom::Manual(6.0);
            viewer.prepare(bounds, 2.0, false, cx);
            let a = viewer.destination_anchor(1, 0.1, 0.2);
            viewer.explicit_anchor(a, None, cx);
            viewer.prepare(bounds, 2.0, false, cx);
            deliver_tiles(viewer, &mut generation);
            let frame1 = viewer.prepare(bounds, 2.0, false, cx);
            let keys1 = keys_of(&frame1);
            let _ = viewer.retire_painted_tiles(&keys1, cx);
            assert!(viewer.last_complete_frame.is_some());

            // Leave less free pool than the distant viewport needs so old + new cannot coexist,
            // while the new viewport fits individually.
            let hog_bytes = pool
                .policy()
                .pool_bytes()
                .saturating_sub(viewer.ledger.used() + 1024);
            let hog = other.reserve_required(hog_bytes);

            let a = viewer.destination_anchor(1, 0.9, 0.2);
            viewer.explicit_anchor(a, None, cx);
            let during = viewer.prepare(bounds, 2.0, false, cx);
            assert!(viewer.page_turn_hold.is_some());
            assert!(!during.images.is_empty());

            deliver_tiles(viewer, &mut generation);
            let settled = viewer.prepare(bounds, 2.0, false, cx);
            assert!(viewer.page_turn_hold.is_none());
            assert!(!settled.images.is_empty());
            other.release(hog);
        });
    }

    /// The reader clicks + again and again without looking, so nothing may slide under the pointer
    /// while the picture of the zoom before is still shown.
    #[gpui::test]
    fn toolbar_buttons_stay_in_place_while_a_zoom_waits_for_its_picture(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = tab::tests::editable_tab("zoom-toolbar-still", cx);
        let handle = cx.update(|window, _| window.window_handle());
        cx.simulate_window_resize(handle, size(px(1440.), px(820.)));
        let mut generation = 1000;
        let places = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
            [
                "previous-page",
                "page-navigation",
                "next-page",
                "zoom-out",
                "actual-size",
                "zoom-in",
                "status-file-size",
                "status-zoom",
            ]
            .map(|id| {
                cx.debug_bounds(id)
                    .unwrap_or_else(|| panic!("missing {id}"))
            })
        };
        view.update(cx, |v, cx| {
            v.zoom = Zoom::Manual(1.0);
            cx.notify();
        });
        places(cx);
        cx.update(|_, cx| view.update(cx, |v, _| deliver_tiles(v, &mut generation)));
        let still = places(cx);
        let waits = |cx: &gpui::VisualTestContext| {
            cx.read(|cx| {
                let hold = view.read(cx).page_turn_hold.as_ref();
                hold.is_some_and(|hold| hold.zoom_before().is_some())
            })
        };
        for (button, steps) in [(5, 6), (3, 9)] {
            let at = still[button].center();
            for step in 0..steps {
                let before = cx.read(|cx| view.read(cx).zoom_percent());
                cx.simulate_click(at, gpui::Modifiers::default());
                assert_eq!(places(cx), still, "button {button}, click {step}");
                let after = cx.read(|cx| view.read(cx).zoom_percent());
                assert_eq!(after > before, button == 5, "button {button}, click {step}");
                assert!(after != before && (waits(cx) || after == 100));
            }
        }
        // A pinch, up to numbers with one digit more.
        for factor in [1.9, 3.1, 2.3, 0.4] {
            view.update(cx, |v, cx| {
                let at = v.page_hitbox.as_ref().unwrap().bounds.center();
                v.zoom_by(factor, at, Duration::ZERO, cx)
            });
            assert_eq!(places(cx), still, "pinch {factor}");
            assert!(waits(cx));
        }
        cx.update(|_, cx| view.update(cx, |v, _| deliver_tiles(v, &mut generation)));
        assert_eq!(places(cx), still, "the new picture arrived");
        cx.simulate_click(still[2].center(), gpui::Modifiers::default());
        assert_eq!(cx.read(|cx| view.read(cx).page), 2);
        assert_eq!(places(cx), still, "the next page has no picture yet");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn dot559_2_page_turn_during_pending_zoom_ends_interactive_zoom_and_blocks_old_page_input(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::Modifiers;
        let (dir, view, cx) = tab::tests::editable_tab("dot559-turn-during-zoom", cx);
        let mut generation = 1000;
        let draw = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| window.draw(cx).clear(cx));
        };
        view.update(cx, |viewer, cx| {
            repeat_page(viewer, 10);
            let doc = viewer.document.as_mut().unwrap();
            let link = json!([{"subtype":"Link","id":"a",
                "rect":[100,680,150,720],"dest":[4]}]);
            doc.text = crate::selection::tests::linked_page(link);
            viewer.continuous = false;
            viewer.zoom = Zoom::Manual(1.0);
            cx.notify();
        });
        draw(cx);
        cx.update(|_, cx| view.update(cx, |v, _| deliver_tiles(v, &mut generation)));
        draw(cx);
        let link_point = cx.read(|cx| {
            let place = view
                .read(cx)
                .document
                .as_ref()
                .unwrap()
                .text
                .placement(1)
                .unwrap();
            let [a, _, _, d, x, y] = place.matrix;
            point(px((a * 110. + x) as f32), px((d * 700. + y) as f32))
        });

        // Start a slow zoom on page 1, then turn to page 2 before it finishes.
        view.update(cx, |v, cx| {
            let c = v.centre();
            v.zoom_to(Zoom::Manual(2.0), c);
            cx.notify();
        });
        draw(cx);
        view.update(cx, |v, cx| {
            v.turn(true);
            cx.notify();
        });
        draw(cx);

        // Toolbar now names page 2: hold must be a non-interactive bounded turn hold,
        // pending zoom indicator is cleared, and Escape must not revert page 1's zoom onto page 2.
        view.update(cx, |v, cx| {
            assert_eq!(v.page, 2);
            assert!(
                v.page_turn_hold
                    .as_ref()
                    .is_none_or(|hold| hold.zoom_before().is_none())
            );
            let bounds = v.page_hitbox.as_ref().unwrap().bounds;
            let frame = v.prepare(bounds, v.scale_factor, false, cx);
            assert!(frame.held, "page turn during zoom must be non-interactive");
            assert!(
                !v.restore_zoom_hold(false, Some(cx)),
                "Escape must not roll back old page zoom onto page 2"
            );
            assert_eq!(v.page, 2);
        });

        // Clicking page 1's link while page 2 is pending must be consumed, not follow page 1's link to page 5.
        cx.simulate_mouse_down(link_point, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(link_point, MouseButton::Left, Modifiers::none());
        cx.read(|cx| {
            let v = view.read(cx);
            assert_eq!(v.page, 2, "old page link must not fire while on page 2");
            assert!(v.page_turn_hold.is_none());
        });

        // Also check the bounded turn deadline expires a turn-converted zoom hold.
        view.update(cx, |v, _| {
            v.jump(1);
            v.zoom = Zoom::Manual(1.0);
        });
        draw(cx);
        cx.update(|_, cx| view.update(cx, |v, _| deliver_tiles(v, &mut generation)));
        draw(cx);
        view.update(cx, |v, cx| {
            let c = v.centre();
            v.zoom_to(Zoom::Manual(2.0), c);
            v.turn(true);
            cx.notify();
        });
        draw(cx);
        assert!(cx.read(|cx| view.read(cx).page_turn_hold.is_some()));
        cx.executor()
            .advance_clock(PAGE_TURN_HOLD_LIMIT + Duration::from_millis(50));
        cx.run_until_parked();
        draw(cx);
        assert!(
            cx.read(|cx| view.read(cx).page_turn_hold.is_none()),
            "turn hold converted from zoom must expire at PAGE_TURN_HOLD_LIMIT"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn pinch_finishes_one_sample_before_requesting_another(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = tab::tests::editable_tab("dot559-no-cand", cx);
        let mut generation = 1000;
        let bounds = cx.update(|window, cx| {
            view.update(cx, |viewer, _| viewer.zoom = Zoom::Manual(1.0));
            window.draw(cx).clear(cx);
            view.update(cx, |viewer, _| deliver_tiles(viewer, &mut generation));
            window.draw(cx).clear(cx);
            view.read(cx).page_hitbox.as_ref().unwrap().bounds
        });
        let sf = cx.read(|cx| view.read(cx).scale_factor);
        let focus = bounds.center();
        view.update(cx, |v, cx| {
            v.zoom_by(1.2, focus, ZOOM_GRACE, cx);
            let first = v.prepare(bounds, sf, false, cx);
            let plan = v.document.as_ref().unwrap().tiles.viewport_plan().to_vec();
            v.zoom_by(1.2, focus, ZOOM_GRACE, cx);
            let second = v.prepare(bounds, sf, false, cx);
            assert_eq!(v.document.as_ref().unwrap().tiles.viewport_plan(), plan);
            assert!(first.images.iter().all(|(_, image, _)| {
                second
                    .images
                    .iter()
                    .any(|(_, shown, _)| Arc::ptr_eq(shown, image))
            }));
            deliver_tiles(v, &mut generation);
            let sharper = v.prepare(bounds, sf, false, cx);
            assert_eq!(sharper.pages, second.pages);
            assert!(
                sharper
                    .images
                    .iter()
                    .any(|(_, _, key)| key.as_ref().is_some_and(|k| plan.contains(k)))
            );
            assert_ne!(v.document.as_ref().unwrap().tiles.viewport_plan(), plan);
        });
        cx.executor()
            .advance_clock(ZOOM_GRACE + Duration::from_millis(5));
        cx.run_until_parked();
        view.update(cx, |v, cx| {
            v.prepare(bounds, sf, false, cx);
            deliver_tiles(v, &mut generation);
            let settled = v.prepare(bounds, sf, false, cx);
            assert!(v.page_turn_hold.is_none());
            assert!((f64::from(settled.zoom) - 1.44).abs() < 1e-3);
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn dot559_4_scroll_during_pending_zoom_cancels_to_presented_scale_and_incomplete_zoom_never_stretches(
        cx: &mut gpui::TestAppContext,
    ) {
        tab::tests::with_reader(cx, |viewer, _, cx| {
            repeat_page(viewer, 10);
            let mut generation = 1;
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.)));
            viewer.continuous = true;
            viewer.zoom = Zoom::Manual(1.0);
            viewer.prepare(bounds, 2.0, false, cx);
            deliver_tiles(viewer, &mut generation);
            let frame1 = viewer.prepare(bounds, 2.0, false, cx);
            let keys1 = keys_of(&frame1);
            let _ = viewer.retire_painted_tiles(&keys1, cx);
            let scroll_before = viewer.scroll;

            // Part A: scroll during pending zoom cancels to presented 1.0x and pans sharply.
            viewer.zoom_to(Zoom::Manual(2.5), viewer.centre());
            viewer.prepare(bounds, 2.0, false, cx);
            assert!(viewer.page_turn_hold.is_some());
            viewer.scroll_delta(0.0, 40.0, None);
            assert_eq!(
                viewer.zoom,
                Zoom::Manual(1.0),
                "scroll during pending zoom cancels back to presented scale"
            );
            assert!(viewer.page_turn_hold.is_none());
            assert!(viewer.scroll.top > scroll_before.top);
            let panned = viewer.prepare(bounds, 2.0, false, cx);
            assert!(!panned.images.is_empty());
            assert!((panned.zoom - 1.0).abs() < 1e-4);
            let target_scale = panned.images[0].2.as_ref().unwrap().scale;
            assert!(
                panned
                    .images
                    .iter()
                    .all(|(_, _, k)| k.as_ref().is_some_and(|k| k.scale == target_scale)),
                "panned frame after cancelling pending zoom shows only sharp presented-scale tiles"
            );
        });

        // Part B: zoom started while old frame is incomplete (no last_complete_frame) never stretches.
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let mut generation = 1;
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.)));
            viewer.continuous = false;
            viewer.zoom = Zoom::Manual(3.0);
            viewer.prepare(bounds, 2.0, false, cx);
            // Deliver only ONE tile of a multi-tile 3.0x page so last_complete_frame stays None.
            let first_key = viewer
                .document
                .as_mut()
                .unwrap()
                .tiles
                .next_visible_request(generation, &viewer.ledger)
                .expect("at least one tile");
            let doc = viewer.document.as_mut().unwrap();
            doc.tiles.delivered(generation, true, &mut viewer.ledger);
            doc.tiles.uploaded(
                &first_key,
                page_picture(image::RgbaImage::new(4, 4)).unwrap(),
                &mut viewer.ledger,
            );
            doc.tiles.painted(&first_key, &mut viewer.ledger);
            generation += 1;
            let partial = viewer.prepare(bounds, 2.0, false, cx);
            assert!(viewer.last_complete_frame.is_none());
            let _ = partial;

            // Zoom to 1.5x without a complete old frame: must NOT paint stretched 3.0x stand-ins.
            viewer.zoom_to(Zoom::Manual(1.5), viewer.centre());
            let during = viewer.prepare(bounds, 2.0, false, cx);
            let target_scale = viewer.planned[0].scale;
            assert!(
                during
                    .images
                    .iter()
                    .all(|(_, _, k)| k.as_ref().is_some_and(|k| k.scale == target_scale)),
                "zoom without complete old frame must never paint stretched old-scale stand-ins"
            );
            deliver_tiles(viewer, &mut generation);
            let done = viewer.prepare(bounds, 2.0, false, cx);
            assert!(!done.images.is_empty());
            assert!(
                done.images
                    .iter()
                    .all(|(_, _, k)| k.as_ref().is_some_and(|k| k.scale == target_scale))
            );
        });
    }

    #[gpui::test]
    fn dot559_5_held_zoom_waits_for_real_retirement_never_exceeding_pool_and_wakes_once(
        cx: &mut gpui::TestAppContext,
    ) {
        tab::tests::with_reader(cx, |viewer, _, cx| {
            repeat_page(viewer, 4);
            let pool = viewer.ledger.pool().clone();
            let mut other = pool.join();
            let mut generation = 1;
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.)));
            viewer.continuous = false;
            viewer.zoom = Zoom::Manual(1.0);
            // Visit page 2 first so its real painted tiles stay retained in cache when we
            // return to page 1, then evict into `draining` when zoom starts.
            viewer.jump(2);
            viewer.prepare(bounds, 2.0, false, cx);
            deliver_tiles(viewer, &mut generation);
            let frame2 = viewer.prepare(bounds, 2.0, false, cx);
            let keys_p2 = keys_of(&frame2);
            let _ = viewer.retire_painted_tiles(&keys_p2, cx);
            let extra_bytes: u64 = keys_p2.iter().map(TileKey::bytes).sum();

            viewer.jump(1);
            viewer.prepare(bounds, 2.0, false, cx);
            deliver_tiles(viewer, &mut generation);
            let frame1 = viewer.prepare(bounds, 2.0, false, cx);
            let keys1 = keys_of(&frame1);
            let _ = viewer.retire_painted_tiles(&keys1, cx);
            let held_bytes: u64 = keys1.iter().map(|k| k.bytes() * 2).sum();
            assert!(
                viewer.ledger.used() >= held_bytes + extra_bytes,
                "retained page 2 tiles must occupy pool ({} vs {} + {})",
                viewer.ledger.used(),
                held_bytes,
                extra_bytes
            );

            // Measure exact bytes needed by the 2.0x target view.
            let geom2 = {
                let prev = viewer.zoom;
                viewer.zoom = Zoom::Manual(2.0);
                let g = viewer.layout((1200.0, 800.0), 2.0);
                viewer.zoom = prev;
                g
            };
            let placed2 = viewer.place(&geom2, 2.0);
            let keys2 = viewer.visible_keys(&placed2, false);
            let target_bytes: u64 = keys2.iter().map(|k| k.bytes() * 2).sum();

            // Size hog so:
            //   held + target <= pool_bytes  (can coexist once draining finishes)
            //   held + draining_gpu + target > pool_bytes (cannot fit NOW while draining!)
            let cap = pool.policy().pool_bytes();
            let want_free = target_bytes + extra_bytes / 2;
            let hog_bytes = cap.saturating_sub(held_bytes + want_free);
            let hog = other.reserve_required(hog_bytes);

            viewer.zoom_to(Zoom::Manual(2.0), viewer.centre());
            let waiting = viewer.prepare(bounds, 2.0, false, cx);
            assert_eq!(
                viewer.zoom,
                Zoom::Manual(2.0),
                "must wait for draining retirement instead of rolling back"
            );
            assert!(viewer.page_turn_hold.is_some());
            assert!((waiting.zoom - 1.0).abs() < 1e-4);
            assert!(
                viewer
                    .document
                    .as_mut()
                    .unwrap()
                    .tiles
                    .next_visible_request(9001, &viewer.ledger)
                    .is_none(),
                "must NOT admit second view while draining lease still occupies pool"
            );
            assert!(
                pool.total_used() <= cap,
                "hard memory ceiling exceeded: {} > {}",
                pool.total_used(),
                cap
            );

            // Advance painted frames until draining actually retires -> wakes plan once.
            let _ = viewer.retire_painted_tiles(&[], cx);
            let _ = viewer.retire_painted_tiles(&[], cx);
            assert!(
                viewer.document.as_ref().unwrap().tiles.needs_plan(),
                "actual retirement must trigger one replan wake"
            );
            viewer.prepare(bounds, 2.0, false, cx);
            assert!(
                viewer
                    .document
                    .as_mut()
                    .unwrap()
                    .tiles
                    .next_visible_request(9002, &viewer.ledger)
                    .is_some(),
                "once draining retired, held + target fits NOW and is admitted"
            );
            assert!(pool.total_used() <= cap);
            other.release(hog);
        });
    }

    #[gpui::test]
    fn dot564_1_decoded_zero_gpu_target_in_viewport_respects_hard_pool_limit(
        cx: &mut gpui::TestAppContext,
    ) {
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let pool = viewer.ledger.pool().clone();
            let mut other = pool.join();
            let mut generation = 1;
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.)));
            viewer.continuous = false;
            viewer.zoom = Zoom::Manual(1.0);
            viewer.prepare(bounds, 2.0, false, cx);
            deliver_tiles(viewer, &mut generation);
            let f1 = viewer.prepare(bounds, 2.0, false, cx);
            let k1: Vec<_> = f1.images.iter().filter_map(|(_, _, k)| k.clone()).collect();
            let _ = viewer.retire_painted_tiles(&k1, cx);

            // Pre-decode 2.0x tiles into cache WITHOUT painting them (gpu charge == 0).
            viewer.zoom_to(Zoom::Manual(2.0), viewer.centre());
            viewer.prepare(bounds, 2.0, false, cx);
            deliver_tiles(viewer, &mut generation);
            // Cancel back to 1.0x before painting 2.0x -> 2.0x tiles remain cached as Retained
            // with CPU charged and GPU == 0.
            let target_keys = viewer.current_visible_keys(viewer.geometry.as_ref().unwrap());
            let target_gpu: u64 = target_keys.iter().map(TileKey::bytes).sum();
            assert!(viewer.restore_zoom_hold(false, None));
            assert!(
                tiles_of(viewer).all_ready(&target_keys),
                "target tiles must remain decoded as Retained with gpu == 0"
            );
            let cap = pool.policy().pool_bytes();
            let hog_bytes = cap.saturating_sub(pool.total_used() + target_gpu / 2);
            let hog = other.reserve_required(hog_bytes);

            // Zooming back to decoded-but-unpainted 2.0x with a full pool must roll back
            // to 1.0x instead of uploading 2.0x over the hard pool limit.
            viewer.zoom_to(Zoom::Manual(2.0), viewer.centre());
            let rolled = viewer.prepare(bounds, 2.0, false, cx);
            assert_eq!(viewer.zoom, Zoom::Manual(1.0));
            assert!((rolled.zoom - 1.0).abs() < 1e-4);
            assert_eq!(
                viewer.editor.feedback_state().map(|n| n.key()),
                Some("zoom.memoryLimited")
            );
            assert!(
                pool.total_used() <= cap,
                "must never exceed hard pool limit: {} > {}",
                pool.total_used(),
                cap
            );
            other.release(hog);
        });
    }

    #[gpui::test]
    fn dot564_2_equalize_widths_is_non_cancellable_and_never_restores_old_geometry(
        cx: &mut gpui::TestAppContext,
    ) {
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let mut generation = 1;
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.)));
            set_pages(viewer, vec![sheet(600.0, 800.0), sheet(1200.0, 800.0)]);
            viewer.continuous = true;
            viewer.equalize_widths = false;
            viewer.zoom = Zoom::FitWidth;
            viewer.jump(1);
            viewer.prepare(bounds, 2.0, false, cx);
            deliver_tiles(viewer, &mut generation);
            let settled = viewer.prepare(bounds, 2.0, false, cx);
            let keys = keys_of(&settled);
            let _ = viewer.retire_painted_tiles(&keys, cx);
            let width_before = viewer.geometry.as_ref().unwrap().page_rects[0].width;

            // 1. Toggling global Equalize Page Widths cannot be cancelled by Escape.
            viewer.set_equalize_widths(true);
            let geom_eq = viewer.geometry.clone().unwrap();
            let scroll_eq = viewer.scroll;
            assert!(
                (geom_eq.page_rects[0].width - width_before).abs() > 1.0,
                "equalize must change mixed-width page geometry"
            );
            assert!(
                !viewer.restore_zoom_hold(false, None),
                "Equalize Page Widths is a global layout change and must not cancel via Escape"
            );
            assert!(viewer.equalize_widths);
            assert_eq!(viewer.scroll, scroll_eq);
            assert!(
                (viewer.geometry.as_ref().unwrap().page_rects[0].width
                    - geom_eq.page_rects[0].width)
                    .abs()
                    < 1e-6
            );

            // 2. Tight memory must not roll back Equalize Page Widths or bring back old geometry.
            let pool = viewer.ledger.pool().clone();
            let mut other = pool.join();
            let hog_bytes = pool
                .policy()
                .pool_bytes()
                .saturating_sub(viewer.ledger.used() + 1024);
            let hog = other.reserve_required(hog_bytes);
            let _ = viewer.prepare(bounds, 2.0, false, cx);
            assert!(viewer.equalize_widths);
            assert_eq!(viewer.scroll, scroll_eq);
            assert_ne!(
                viewer.editor.feedback_state().map(|n| n.key()),
                Some("zoom.memoryLimited")
            );
            other.release(hog);

            // Settle equalized layout, start a pending zoom, then toggle Equalize off:
            // Escape must NOT restore the pre-toggle equalized geometry.
            deliver_tiles(viewer, &mut generation);
            let eq_settled = viewer.prepare(bounds, 2.0, false, cx);
            let eq_keys = keys_of(&eq_settled);
            let _ = viewer.retire_painted_tiles(&eq_keys, cx);
            viewer.zoom_to(Zoom::Manual(2.0), viewer.centre());
            viewer.prepare(bounds, 2.0, false, cx);
            assert!(viewer.zoom_hold_before().is_some());
            viewer.set_equalize_widths(false);
            let scroll_after = viewer.scroll;
            assert!(
                !viewer.restore_zoom_hold(false, None),
                "toggling Equalize during a zoom must end the cancellable zoom hold"
            );
            assert!(!viewer.equalize_widths);
            assert_eq!(viewer.scroll, scroll_after);
        });
    }

    #[gpui::test]
    fn layout_switch_is_non_reversible_and_reaches_wanted_layout_when_memory_frees(
        cx: &mut gpui::TestAppContext,
    ) {
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.)));
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let mut generation = 1;
            viewer
                .document
                .as_mut()
                .unwrap()
                .tiles
                .close(&mut viewer.ledger);
            for _ in 0..3 {
                viewer.retire_painted_tiles(&[], cx);
            }
            let pool = crate::ledger::Pool::new(crate::ledger::Policy::CONSTRAINED);
            viewer.ledger = pool.join();
            let mut other = pool.join();

            // Settle Single + continuous at 1.0x.
            viewer.continuous = true;
            viewer.view_mode = layout::ViewMode::Single;
            viewer.zoom = Zoom::Manual(1.0);
            let _ = viewer.prepare(bounds, 2.0, false, cx);
            deliver_tiles(viewer, &mut generation);
            let settled = viewer.prepare(bounds, 2.0, false, cx);
            let keys = keys_of(&settled);
            let _ = viewer.retire_painted_tiles(&keys, cx);

            // Fill pool so Single + Facing cannot coexist.
            let hog_bytes = pool
                .policy()
                .pool_bytes()
                .saturating_sub(viewer.ledger.used() + 1024);
            let hog = other.reserve_required(hog_bytes);

            // 1. Switch Single -> Facing on the same indicated page: bounded Turn(false), not Zoom.
            viewer.set_view_mode(layout::ViewMode::Facing);
            assert!(
                viewer.zoom_hold_before().is_none(),
                "layout switch must be a bounded non-reversible transition, not a Zoom hold"
            );
            assert!(
                matches!(
                    viewer.page_turn_hold.as_ref().map(|h| &h.kind),
                    Some(HoldKind::Turn(false))
                ),
                "layout switch must hold non-interactively as HoldKind::Turn(false)"
            );
            let during_facing = viewer.prepare(bounds, 2.0, false, cx);
            assert!(
                during_facing.held,
                "layout switch hold must be non-interactive (frame.held)"
            );
            assert_eq!(
                viewer.view_mode,
                layout::ViewMode::Facing,
                "full memory pool must not roll back a Facing layout switch"
            );
            assert!(!viewer.restore_zoom_hold(true, Some(cx)));
            assert_eq!(viewer.view_mode, layout::ViewMode::Facing);

            // Once memory frees, delivering tiles completes in the wanted Facing layout.
            other.release(hog);
            let _ = viewer.prepare(bounds, 2.0, false, cx);
            deliver_tiles(viewer, &mut generation);
            let facing_frame = viewer.prepare(bounds, 2.0, false, cx);
            let fkeys = keys_of(&facing_frame);
            let _ = viewer.retire_painted_tiles(&fkeys, cx);
            assert_eq!(viewer.view_mode, layout::ViewMode::Facing);
            assert!(!facing_frame.images.is_empty());

            // 2. Switch continuous -> paged under a full memory pool: bounded Turn(false).
            let hog_bytes2 = pool
                .policy()
                .pool_bytes()
                .saturating_sub(viewer.ledger.used() + 1024);
            let hog2 = other.reserve_required(hog_bytes2);
            viewer.set_continuous(false);
            assert!(
                viewer.zoom_hold_before().is_none(),
                "continuous/paged switch must not enter a reversible Zoom hold"
            );
            assert!(
                matches!(
                    viewer.page_turn_hold.as_ref().map(|h| &h.kind),
                    Some(HoldKind::Turn(false))
                ),
                "continuous/paged switch must hold non-interactively as HoldKind::Turn(false)"
            );
            let _ = viewer.prepare(bounds, 2.0, false, cx);
            assert!(!viewer.continuous);

            other.release(hog2);
            let _ = viewer.prepare(bounds, 2.0, false, cx);
            deliver_tiles(viewer, &mut generation);
            let paged_frame = viewer.prepare(bounds, 2.0, false, cx);
            assert!(!viewer.continuous);
            assert!(!paged_frame.images.is_empty());
        });
    }

    #[gpui::test]
    fn rotate_hold_is_non_interactive_blocks_wrong_clicks_and_bookmarks_target_view(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::Modifiers;
        let (dir, view, cx) = tab::tests::editable_tab("rotate-hold-non-interactive", cx);
        let mut generation = 1000;
        let draw = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| window.draw(cx).clear(cx));
        };
        let pdf_to_screen = |viewer: &Viewer, x: f64, y: f64| {
            let place = viewer.document.as_ref().unwrap().text.placement(1).unwrap();
            let [a, b, c, d, e, f] = place.matrix;
            point(
                px((a * x + c * y + e) as f32),
                px((b * x + d * y + f) as f32),
            )
        };
        view.update(cx, |viewer, cx| {
            repeat_page(viewer, 5);
            let doc = viewer.document.as_mut().unwrap();
            let links = json!([
                {"subtype":"Link","id":"center","rect":[200,320,420,480],"dest":[4]},
                {"subtype":"Link","id":"corner","rect":[80,620,220,740],"dest":[3]}
            ]);
            doc.text = crate::selection::tests::linked_page(links);
            viewer.continuous = false;
            viewer.zoom = Zoom::Manual(3.0);
            cx.notify();
        });
        draw(cx);
        view.update(cx, |v, cx| {
            let g = v.geometry.as_ref().unwrap().clone();
            let rect = g.page_rects[0];
            v.scroll.left = rect.left + rect.width * 0.25;
            v.scroll.top = rect.top + rect.height * 0.20;
            cx.notify();
        });
        draw(cx);
        cx.update(|_, cx| view.update(cx, |v, _| deliver_tiles(v, &mut generation)));
        draw(cx);

        let old_point = cx.read(|cx| {
            let v = view.read(cx);
            assert!(v.last_complete_frame.is_some());
            v.reading_point(1, true).unwrap()
        });

        // 1. Rotate 90 degrees on the same page with the 0° picture held.
        view.update(cx, |v, cx| {
            v.rotate(1);
            cx.notify();
        });
        draw(cx);

        let new_center_link_pt = view.update(cx, |v, cx| {
            assert_eq!(v.page, 1);
            assert_eq!(v.rotation, 90);
            assert!(
                matches!(
                    v.page_turn_hold.as_ref().map(|h| &h.kind),
                    Some(HoldKind::Turn(false))
                ),
                "rotation hold must be non-interactive HoldKind::Turn(false)"
            );
            let bounds = v.page_hitbox.as_ref().unwrap().bounds;
            let frame = v.prepare(bounds, v.scale_factor, false, cx);
            assert!(frame.held, "rotation hold frame must not be interactive");
            let target_point = v.reading_point(1, true).unwrap();
            assert!(
                (target_point[0] - old_point[0]).abs() > 20.0
                    || (target_point[1] - old_point[1]).abs() > 20.0,
                "90° target reading point {target_point:?} must differ from 0° {old_point:?}"
            );
            // Bookmark created while rotation is held records the target 90° view.
            let bookmark = v.current_bookmark("RotatedHeld");
            let coords = bookmark["originalDestination"]["coordinates"]
                .as_array()
                .expect("XYZ coordinates");
            let bx = coords[0].as_f64().unwrap();
            let by = coords[1].as_f64().unwrap();
            assert!(
                (bx - target_point[0]).abs() < 0.1 && (by - target_point[1]).abs() < 0.1,
                "bookmark recorded {bx:?},{by:?} instead of target {target_point:?} (old {old_point:?})"
            );
            pdf_to_screen(v, 310.0, 400.0)
        });

        // Clicking the link at the new rotated coordinates must be consumed:
        // no link jump, no text selection, and the hold ends.
        cx.simulate_mouse_down(new_center_link_pt, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(new_center_link_pt, MouseButton::Left, Modifiers::none());
        cx.read(|cx| {
            let v = view.read(cx);
            assert_eq!(
                v.page, 1,
                "click on held rotation must not follow rotated link"
            );
            assert!(
                !v.document.as_ref().unwrap().text.has_selection(),
                "click on held rotation must not select text"
            );
            assert!(
                v.page_turn_hold.is_none(),
                "click on held rotation must end the hold"
            );
        });

        // 2. Re-settle at 90°, rotate again to 180°, and click where the old picture painted the link.
        draw(cx);
        cx.update(|_, cx| view.update(cx, |v, _| deliver_tiles(v, &mut generation)));
        draw(cx);
        let held_90_link_pt = cx.read(|cx| pdf_to_screen(view.read(cx), 310.0, 400.0));
        view.update(cx, |v, cx| {
            v.rotate(1);
            cx.notify();
        });
        draw(cx);
        assert!(cx.read(|cx| {
            view.read(cx)
                .page_turn_hold
                .as_ref()
                .is_some_and(|h| !h.interactive())
        }));
        // Clicking at the old painted link location must not follow link or select text.
        cx.simulate_mouse_down(held_90_link_pt, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(held_90_link_pt, MouseButton::Left, Modifiers::none());
        cx.read(|cx| {
            let v = view.read(cx);
            assert_eq!(v.page, 1, "click at old painted link must not jump");
            assert!(!v.document.as_ref().unwrap().text.has_selection());
            assert!(v.page_turn_hold.is_none(), "click must end the hold");
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_zoom_during_a_page_turn_uses_only_the_destination_as_a_pinch_preview(
        cx: &mut gpui::TestAppContext,
    ) {
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.)));
        for grace in [Duration::ZERO, ZOOM_GRACE] {
            let (_dir, view, cx) = tab::tests::editable_tab("dot564-zoom-during-turn", cx);
            view.update(cx, |viewer, _| {
                repeat_page(viewer, 3);
                viewer.continuous = false;
            });

            let mut generation = 1;
            // 1. Cache a lower-scale (0.5x) complete raster for page 2.
            view.update(cx, |viewer, cx| {
                viewer.zoom = Zoom::Manual(0.5);
                viewer.jump(2);
                viewer.prepare(bounds, 2.0, false, cx);
                deliver_tiles(viewer, &mut generation);
                let f = viewer.prepare(bounds, 2.0, false, cx);
                let ks: Vec<_> = f.images.iter().filter_map(|(_, _, k)| k.clone()).collect();
                let _ = viewer.retire_painted_tiles(&ks, cx);

                // 2. Settle page 1 at 1.0x so page 1 can be held during a turn.
                viewer.zoom = Zoom::Manual(1.0);
                viewer.jump(1);
                viewer.prepare(bounds, 2.0, false, cx);
                deliver_tiles(viewer, &mut generation);
                let f1 = viewer.prepare(bounds, 2.0, false, cx);
                let k1: Vec<_> = f1.images.iter().filter_map(|(_, _, k)| k.clone()).collect();
                let _ = viewer.retire_painted_tiles(&k1, cx);

                // 3. Turn 1 -> 2 (starts bounded 1s Turn hold), then pinch before page 2 arrives.
                viewer.jump(2);
                let during_turn = viewer.prepare(bounds, 2.0, false, cx);
                assert!(viewer.page_turn_hold.is_some());
                assert!((during_turn.zoom - 1.0).abs() < 1e-4);
                viewer.zoom_by(2.0, bounds.center(), grace, cx);
                let next = viewer.prepare(bounds, 2.0, false, cx);
                if !grace.is_zero() {
                    assert_eq!(next.zoom, 2.);
                    assert!(!next.images.is_empty());
                    assert!(
                        next.images
                            .iter()
                            .all(|(_, _, k)| k.as_ref().is_some_and(|k| k.page == 2))
                    );
                }
            });

            // 4. Let the 1-second page-turn deadline expire while target 2.0x tiles are NOT ready.
            cx.executor()
                .advance_clock(PAGE_TURN_HOLD_LIMIT + Duration::from_millis(50));
            cx.run_until_parked();

            view.update(cx, |viewer, cx| {
                assert!(
                    viewer.page_turn_hold.is_none(),
                    "bounded page-turn hold must expire after 1s"
                );
                let after_deadline = viewer.prepare(bounds, 2.0, false, cx);
                assert_eq!(after_deadline.images.is_empty(), grace.is_zero());
                assert_eq!(after_deadline.shell_labels.is_empty(), !grace.is_zero());

                // 5. Deliver sharp 2.0x tiles -> reveals sharply at exact scale.
                deliver_tiles(viewer, &mut generation);
                let sharp = viewer.prepare(bounds, 2.0, false, cx);
                assert!(!sharp.images.is_empty());
                assert!(sharp.shell_labels.is_empty());
                assert!((sharp.zoom - 2.0).abs() < 1e-4);
            });
        }
    }

    #[gpui::test]
    fn tile_upload_reserves_and_repeats_a_texel_border(cx: &mut gpui::TestAppContext) {
        tab::tests::with_reader(cx, |viewer, _, _| {
            let doc = viewer.document.as_mut().unwrap();
            let ledger = &mut viewer.ledger;
            doc.tiles.close(ledger);
            doc.tiles.frame_painted(ledger);
            doc.tiles.frame_painted(ledger);
            let (before_cpu, before_gpu) = (ledger.cpu(), ledger.gpu());
            let key = TileKey {
                document: doc.id,
                revision: Arc::clone(&doc.revision),
                exact_placement: false,
                appearance: 0,
                page: 1,
                rotation: 0,
                scale: 1.0f64.to_bits(),
                raster: (2, 3),
                rect: [0, 0, 2, 3],
            };
            doc.tiles.plan(vec![key.clone()], ledger);
            assert_eq!(doc.tiles.next_request(9001, ledger), Some(key.clone()));
            let pixels: Vec<u8> = (0..24).collect();
            assert_eq!(
                doc.upload(9001, 2, 3, pixels.clone(), false, ledger)
                    .unwrap(),
                Some(key.clone())
            );
            let image = doc.tiles.image(&key).unwrap();
            assert_eq!((image.size(0).width.0, image.size(0).height.0), (4, 5));
            for y in 0..5usize {
                for x in 0..4usize {
                    let src = (y.saturating_sub(1).min(2) * 2 + x.saturating_sub(1).min(1)) * 4;
                    let dst = (y * 4 + x) * 4;
                    assert_eq!(
                        &image.as_bytes(0).unwrap()[dst..dst + 4],
                        &pixels[src..src + 4]
                    );
                }
            }
            assert_eq!(ledger.cpu() - before_cpu, 80);
            doc.tiles.painted(&key, ledger);
            assert_eq!(ledger.gpu() - before_gpu, 80);
        });
    }

    #[test]
    fn rotated_page_picture_keeps_the_repeated_edge_and_inner_orientation() {
        let img = image::RgbaImage::from_raw(2, 3, (0..24).collect()).unwrap();
        let raw = page_picture(img.clone()).unwrap();
        for (angle, rotated) in [
            (90, image::imageops::rotate90(&img)),
            (180, image::imageops::rotate180(&img)),
            (270, image::imageops::rotate270(&img)),
        ] {
            let actual = rotate_render_image(&raw, angle).unwrap();
            let expected = page_picture(rotated).unwrap();
            assert_eq!(actual.size(0), expected.size(0));
            assert_eq!(actual.as_bytes(0), expected.as_bytes(0));
        }
    }

    #[gpui::test]
    fn main_view_never_settles_on_same_key_disk_preview_and_replaces_with_engine_pixels(
        cx: &mut gpui::TestAppContext,
    ) {
        tab::tests::with_reader(cx, |viewer, window, cx| {
            let page = sheet(128.0, 192.0);
            set_pages(viewer, vec![page]);
            let doc = viewer.document.as_mut().unwrap();
            doc.tiles.close(&mut viewer.ledger);
            doc.tiles.frame_painted(&mut viewer.ledger);
            doc.tiles.frame_painted(&mut viewer.ledger);
            viewer.planned.clear();
            viewer.ahead.clear();
            viewer.zoom = Zoom::Manual(1.0);
            viewer.rotation = 0;

            // Marked 128x192 BGRA pixels with crisp 1 px alternating stripes that JPEG lossy
            // compression alters, so we can distinguish lossless engine pixels from disk JPEG.
            let mut lossless_bgra = vec![240u8; 128 * 192 * 4];
            for y in 0..192usize {
                for x in 0..128usize {
                    let idx = (y * 128 + x) * 4;
                    if (x + y) % 2 == 0 && (40..88).contains(&x) && (60..132).contains(&y) {
                        lossless_bgra[idx..idx + 4].copy_from_slice(&[15, 230, 35, 255]);
                    } else {
                        lossless_bgra[idx..idx + 4].copy_from_slice(&[245, 240, 235, 255]);
                    }
                }
            }
            let disk_jpeg: Arc<[u8]> = Arc::from(
                crate::preview_cache::encode_bgra_to_jpeg(&lossless_bgra, 128, 192).unwrap(),
            );
            let (_, _, decoded_jpeg_bgra) =
                crate::preview_cache::decode_jpeg_to_bgra(&disk_jpeg).unwrap();
            assert_ne!(
                decoded_jpeg_bgra, lossless_bgra,
                "JPEG round-trip must alter the marked pattern"
            );

            // Seed the on-disk preview cache in RAM and hydrate the page list first.
            {
                let doc = viewer.document.as_mut().unwrap();
                doc.preview_cached_pages.insert(1);
                doc.preview_cached_jpeg_bytes = disk_jpeg.len();
                doc.preview_cached_jpegs.insert(1, Arc::clone(&disk_jpeg));
            }
            // Size the single-column rail so its target bucket matches the 128 px disk preview.
            let rail_bounds = Bounds::new(point(px(0.), px(0.)), size(px(160.), px(400.)));
            viewer.prepare_rail(rail_bounds, 1.0, cx);
            let thumb_key = viewer.thumbnail_key_for(0, 128).expect("128px thumb key");
            assert_eq!(thumb_key.raster, (128, 192));
            let disk_img = {
                let doc = viewer.document.as_ref().unwrap();
                let (k, img) = doc
                    .tiles
                    .thumbnail_image(&thumb_key)
                    .expect("rail must hydrate disk preview");
                assert_eq!(k, &thumb_key);
                Arc::clone(img)
            };
            // Paint the hydrated disk preview in the rail so it carries a GPU charge too.
            viewer
                .document
                .as_mut()
                .unwrap()
                .tiles
                .painted(&thumb_key, &mut viewer.ledger);
            let tile_bytes = thumb_key.bytes();
            assert_eq!(viewer.ledger.cpu(), tile_bytes);
            assert_eq!(viewer.ledger.gpu(), tile_bytes);

            // Now prepare the main view at 1.0 zoom / 1.0 scale factor: its key equals thumb_key!
            let page_bounds = Bounds::new(point(px(0.), px(0.)), size(px(600.), px(500.)));
            let waiting_frame = viewer.prepare(page_bounds, 1.0, false, cx);
            assert_eq!(
                viewer.planned.first(),
                Some(&thumb_key),
                "main view tile key must match hydrated disk preview key"
            );
            assert!(
                waiting_frame.waiting,
                "main view must not treat the disk JPEG as sharp"
            );
            assert!(
                matches!(&waiting_frame.images[..], [(_, shown, _)] if Arc::ptr_eq(shown, &disk_img)),
                "the page list's picture lies on the sheet until the sharp one is there"
            );
            // A real non-preview engine request goes out for sharp pixels, while no duplicate
            // rail request is emitted and the page list keeps showing the disk preview.
            let in_flight_gen = 9001u64;
            {
                let doc = viewer.document.as_mut().unwrap();
                assert_eq!(
                    doc.tiles
                        .next_visible_request(in_flight_gen, &viewer.ledger),
                    Some(thumb_key.clone()),
                    "a real exact viewport request must go out for sharp pixels"
                );
                assert!(!doc.tiles.is_thumbnail(&thumb_key));
                assert_eq!(
                    doc.tiles
                        .next_rail_request(in_flight_gen + 1, &viewer.ledger),
                    None
                );
                let (_, rail_img) = doc
                    .tiles
                    .thumbnail_image(&thumb_key)
                    .expect("rail must keep showing disk preview while engine renders");
                assert!(Arc::ptr_eq(rail_img, &disk_img));
                assert!(!doc.tiles.at_rest());
            }

            // Deliver lossless engine pixels for the real in-flight request.
            let doc_id = viewer.document.as_ref().unwrap().id;
            answer(
                viewer,
                doc_id,
                reader::RequestKind::Tile,
                Ok(Reply::Tile(crate::engine::Tile {
                    generation: in_flight_gen,
                    width: 128,
                    height: 192,
                    reused: false,
                    fonts: None,
                    pixels: lossless_bgra.clone(),
                })),
                cx,
            );
            let sharp_frame = viewer.prepare(page_bounds, 1.0, false, cx);
            assert!(!sharp_frame.waiting, "sharp engine pixels settle the view");
            assert_eq!(sharp_frame.images.len(), 1);
            let final_image = Arc::clone(&sharp_frame.images[0].1);
            assert_eq!(
                (final_image.size(0).width.0, final_image.size(0).height.0),
                (130, 194)
            );
            let bytes = final_image.as_bytes(0).unwrap();
            for y in 0..192usize {
                let dst = ((y + 1) * 130 + 1) * 4;
                let src = y * 128 * 4;
                assert_eq!(
                    &bytes[dst..dst + 128 * 4],
                    &lossless_bgra[src..src + 128 * 4],
                    "final main-view inner pixels must be lossless engine pixels"
                );
            }
            // Rail seamlessly upgrades to the same sharp image.
            {
                let doc = viewer.document.as_ref().unwrap();
                let (_, rail_img) = doc
                    .tiles
                    .thumbnail_image(&thumb_key)
                    .expect("rail shows sharp image");
                assert!(Arc::ptr_eq(rail_img, &final_image));
            }
            // Paint both main view and rail with the sharp key, then drain retired disk image.
            let keys = vec![thumb_key.clone(), thumb_key.clone()];
            let dropped1 = viewer.painted(keys, false, window, cx);
            assert!(dropped1.is_empty());
            let dropped2 = viewer.painted(vec![thumb_key.clone()], false, window, cx);
            assert_eq!(
                dropped2
                    .iter()
                    .filter(|img| Arc::ptr_eq(img, &disk_img))
                    .count(),
                1,
                "retired disk preview must drop exactly once after a frame without it"
            );
            assert_eq!(viewer.ledger.cpu(), tile_bytes);
            assert_eq!(viewer.ledger.gpu(), tile_bytes);
            assert_eq!(viewer.ledger.leases(), 1);
            assert!(viewer.document.as_ref().unwrap().tiles.at_rest());
        });
    }

    #[gpui::test]
    fn a_page_without_its_characters_is_asked_for_once_more_with_the_fonts(
        cx: &mut gpui::TestAppContext,
    ) {
        let (_dir, view, cx) = tab::tests::editable_tab("system-fonts", cx);
        let (listed, fonts) = futures::channel::oneshot::channel();
        let fonts = futures::FutureExt::shared(fonts);
        let keys = |cx: &mut gpui::VisualTestContext| {
            view.read_with(cx, |viewer, _| {
                let doc = viewer.document.as_ref().unwrap();
                [doc.appearance_on(1), doc.appearance_on(2)]
            })
        };
        let [first, second] = keys(cx);
        view.update(cx, |viewer, cx| {
            let doc = viewer.document.as_ref().unwrap();
            let key = doc.idle_preview_key(1).unwrap();
            // Two tiles of one page.
            doc.redraw_with_fonts(&key, fonts.clone(), cx);
            doc.redraw_with_fonts(&key, fonts, cx);
        });
        cx.run_until_parked();
        assert_eq!(keys(cx), [first, second]);
        listed.send(()).unwrap();
        cx.run_until_parked();
        assert_eq!(keys(cx), [first.wrapping_add(1), second]);
    }

    #[gpui::test]
    fn warmed_preview_membership_publishes_only_after_write_success_and_suppresses_refused_writes(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = tab::tests::editable_tab("warm-write-ack", cx);
        let pdf_path = dir.join("book.pdf");
        fs::write(&pdf_path, b"%PDF-1.4\n").unwrap();
        let page = sheet(612.0, 792.0);
        let pages = vec![page; 4];
        let opened = Readers::default().inert_pdf_pages(pdf_path, pages.clone());
        let bgra = vec![235u8; 128 * 166 * 4];
        let rail_bounds = Bounds::new(point(px(0.), px(0.)), size(px(260.), px(400.)));

        // 1. Refused write (budget smaller than one JPEG): while held AND after failure,
        // page 1 must never be published or offered to a disk reader, pacing must not resume,
        // page 1 must not be retried, and on-demand engine rendering stays eligible.
        let tiny_hash = format!("{:064x}", 0x1111u64);
        let tiny_cache = Arc::new(
            crate::preview_cache::open_document_with_hash(&dir, &tiny_hash, pages.len(), 1_000)
                .unwrap()
                .cache
                .with_max_bytes(200),
        );
        let doc_id = view.update(cx, |viewer, cx| {
            set_pages(viewer, pages.clone());
            let doc = viewer.document.as_mut().unwrap();
            doc.session = opened.reader.subscribe().0;
            doc.preview_cache = Some(Arc::clone(&tiny_cache));
            doc.tiles.close(&mut viewer.ledger);
            doc.tiles.frame_painted(&mut viewer.ledger);
            doc.tiles.frame_painted(&mut viewer.ledger);
            let key = doc.idle_preview_key(1).unwrap();
            doc.idle_preview_in_flight = Some((501, key));
            let id = doc.id;
            viewer.rested = true;
            viewer.backdate_last_input_for_test(Duration::from_secs(3));
            answer(
                viewer,
                id,
                reader::RequestKind::Tile,
                Ok(Reply::Tile(crate::engine::Tile {
                    generation: 501,
                    width: 128,
                    height: 166,
                    reused: false,
                    fonts: None,
                    pixels: bgra.clone(),
                })),
                cx,
            );
            // While the background write is still held (before run_until_parked):
            let doc = viewer.document.as_ref().unwrap();
            assert!(
                !doc.preview_cached_pages.contains(&1),
                "page must not count as cached before disk write succeeds"
            );
            assert!(
                doc._preview_warm_task.is_none(),
                "pacing must wait for write acknowledgement"
            );
            viewer.prepare_rail(rail_bounds, 1.0, cx);
            let doc = viewer.document.as_ref().unwrap();
            assert!(
                !doc.preview_loading_pages.contains(&1),
                "uncommitted page must never be offered to a disk reader"
            );
            id
        });
        cx.run_until_parked();
        view.update(cx, |viewer, cx| {
            let doc = viewer.document.as_ref().unwrap();
            assert!(!doc.preview_cached_pages.contains(&1));
            assert!(doc._preview_warm_task.is_none());
            viewer.prepare_rail(rail_bounds, 1.0, cx);
            assert!(
                !viewer
                    .document
                    .as_ref()
                    .unwrap()
                    .preview_loading_pages
                    .contains(&1)
            );
            // Trying to warm again must not retry the refused page in this open pass.
            let before_queued = opened.reader.queued_tiles().len();
            viewer.dispatch_next_idle_preview(doc_id, cx);
            let after_queued = opened.reader.queued_tiles();
            assert!(
                !after_queued[before_queued..].iter().any(|&(p, _)| p == 1),
                "refused warm page must not be retried in the same open pass: {after_queued:?}"
            );
            // On-demand engine rendering of page 1 remains eligible (not refused in Tiles).
            let doc = viewer.document.as_ref().unwrap();
            let key = doc.idle_preview_key(1).unwrap();
            assert!(!doc.tiles.refused(&key));
        });

        // A page with a cut picture is never stored, and not asked for again.
        view.update(cx, |viewer, cx| {
            let doc = viewer.document.as_mut().unwrap();
            doc.idle_preview_in_flight = Some((601, doc.idle_preview_key(3).unwrap()));
            let tile = crate::engine::Tile {
                generation: 601,
                width: 128,
                height: 166,
                reused: false,
                fonts: None,
                pixels: bgra.clone(),
            };
            answer(
                viewer,
                doc_id,
                reader::RequestKind::Tile,
                Ok(Reply::PartialTile(tile)),
                cx,
            );
            let doc = viewer.document.as_mut().unwrap();
            assert!(!doc.preview_writing_pages.contains(&3));
            assert!(doc.preview_skip_warm(3));
            doc._preview_warm_task = None;
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            let doc = view.read(cx).document.as_ref().unwrap();
            assert!(!doc.preview_cached_pages.contains(&3));
        });

        // 2. Successful write publishes membership and resumes pacing only after acknowledgement.
        let ok_hash = format!("{:064x}", 0x2222u64);
        let ok_cache = Arc::new(
            crate::preview_cache::open_document_with_hash(&dir, &ok_hash, pages.len(), 1_000)
                .unwrap()
                .cache,
        );
        view.update(cx, |viewer, cx| {
            let doc = viewer.document.as_mut().unwrap();
            doc.id += 1;
            doc.preview_cache = Some(Arc::clone(&ok_cache));
            doc.preview_cached_pages.clear();
            doc.preview_cached_jpegs.clear();
            doc.preview_cached_jpeg_bytes = 0;
            doc.preview_writing_pages.clear();
            doc.preview_warm_failed_pages.clear();
            doc.idle_preview_in_flight = Some((502, doc.idle_preview_key(1).unwrap()));
            doc._preview_warm_task = None;
            let id = doc.id;
            answer(
                viewer,
                id,
                reader::RequestKind::Tile,
                Ok(Reply::Tile(crate::engine::Tile {
                    generation: 502,
                    width: 128,
                    height: 166,
                    reused: false,
                    fonts: None,
                    pixels: bgra.clone(),
                })),
                cx,
            );
            let doc = viewer.document.as_ref().unwrap();
            assert!(!doc.preview_cached_pages.contains(&1));
            assert!(doc._preview_warm_task.is_none());
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            let viewer = view.read(cx);
            let doc = viewer.document.as_ref().unwrap();
            assert!(doc.preview_cached_pages.contains(&1));
            assert!(doc.preview_cached_jpegs.contains_key(&1));
            if viewer.can_schedule_preview_warm(cx) {
                assert!(doc._preview_warm_task.is_some());
            }
        });

        // 3. Reopen before write acknowledgement ignores the stale callback.
        view.update(cx, |viewer, cx| {
            let doc = viewer.document.as_mut().unwrap();
            doc.preview_cached_pages.clear();
            doc.preview_cached_jpegs.clear();
            doc.preview_cached_jpeg_bytes = 0;
            doc.idle_preview_in_flight = Some((503, doc.idle_preview_key(2).unwrap()));
            doc._preview_warm_task = None;
            let stale_id = doc.id;
            answer(
                viewer,
                stale_id,
                reader::RequestKind::Tile,
                Ok(Reply::Tile(crate::engine::Tile {
                    generation: 503,
                    width: 128,
                    height: 166,
                    reused: false,
                    fonts: None,
                    pixels: bgra.clone(),
                })),
                cx,
            );
            // Reopen (new document id) before background write completes.
            let doc = viewer.document.as_mut().unwrap();
            doc.id = stale_id + 1;
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            let doc = view.read(cx).document.as_ref().unwrap();
            assert!(
                !doc.preview_cached_pages.contains(&2),
                "stale write acknowledgement from closed document must not publish into reopened one"
            );
            assert!(!doc.preview_cached_jpegs.contains_key(&2));
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn relative_zoom_starts_from_the_scale_of_the_page_under_the_pointer(
        cx: &mut gpui::TestAppContext,
    ) {
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let tall = sheet(500.0, 600.0);
            let short = sheet(500.0, 300.0);
            let viewport_h = 600.0 + layout::GUTTER * 2.0;
            let bounds = Bounds::new(
                point(px(0.), px(0.)),
                size(px(1200.), px(viewport_h as f32)),
            );

            // 1. Mixed heights (500x600 and 500x300) in continuous Fit Height:
            // indicator stays on page 1 (scale 1.0), pointer is on page 2 (scale 2.0).
            {
                set_pages(viewer, vec![tall, short]);
            }
            viewer.continuous = true;
            viewer.zoom = Zoom::FitHeight;
            viewer.page = 1;
            viewer.scroll = Scroll::default();
            viewer.prepare(bounds, 1.0, false, cx);
            // Scroll partway down page 1 so page 1 remains indicator while page 2 is visible.
            viewer.scroll.top = 200.0;
            viewer.prepare(bounds, 1.0, false, cx);
            assert_eq!(viewer.page, 1, "indicator must stay on page 1");
            let p2_before = viewer.geometry.as_ref().unwrap().page_rects[1];
            assert!((p2_before.height - 600.0).abs() < 1.0, "{p2_before:?}");
            let pointer_on_p2 = point(
                px((p2_before.left + p2_before.width / 2.0 - viewer.scroll.left) as f32),
                px((p2_before.top + 80.0 - viewer.scroll.top) as f32),
            );

            viewer.zoom_by(1.1, pointer_on_p2, Duration::ZERO, cx);
            let p2_after = viewer.geometry.as_ref().unwrap().page_rects[1];
            assert!(
                (p2_after.height - 660.0).abs() < 1.0,
                "a +10% gesture over the 500x300 page must grow it from 600 to 660 logical px, got {}",
                p2_after.height
            );

            // 2. Pointer in the side gutter beside page 2 uses page 2's row scale too.
            viewer.zoom = Zoom::FitHeight;
            viewer.page = 1;
            viewer.scroll = Scroll {
                left: 0.0,
                top: 200.0,
                ..Default::default()
            };
            viewer.prepare(bounds, 1.0, false, cx);
            assert_eq!(viewer.page, 1);
            let p2_gutter_before = viewer.geometry.as_ref().unwrap().page_rects[1];
            let pointer_in_gutter = point(
                px(8.0),
                px((p2_gutter_before.top + 80.0 - viewer.scroll.top) as f32),
            );
            viewer.zoom_by(1.1, pointer_in_gutter, Duration::ZERO, cx);
            let p2_gutter_after = viewer.geometry.as_ref().unwrap().page_rects[1];
            assert!(
                (p2_gutter_after.height - 660.0).abs() < 1.0,
                "gutter beside page 2 must use page 2's scale (660 px), got {}",
                p2_gutter_after.height
            );

            // 3. Equal heights (500x600 and 500x600): +10% grows page 2 from 600 to 660 px.
            {
                set_pages(viewer, vec![tall, tall]);
            }
            viewer.zoom = Zoom::FitHeight;
            viewer.page = 1;
            viewer.scroll = Scroll {
                left: 0.0,
                top: 200.0,
                ..Default::default()
            };
            viewer.prepare(bounds, 1.0, false, cx);
            let eq_p2_before = viewer.geometry.as_ref().unwrap().page_rects[1];
            let pointer_eq = point(
                px((eq_p2_before.left + eq_p2_before.width / 2.0 - viewer.scroll.left) as f32),
                px((eq_p2_before.top + 80.0 - viewer.scroll.top) as f32),
            );
            viewer.zoom_by(1.1, pointer_eq, Duration::ZERO, cx);
            let eq_p2_after = viewer.geometry.as_ref().unwrap().page_rects[1];
            assert!(
                (eq_p2_after.height - 660.0).abs() < 1.0,
                "equal heights must grow from 600 to 660 px, got {}",
                eq_p2_after.height
            );

            // 4. Missing geometry falls back to the indicator scale cleanly.
            viewer.zoom = Zoom::Manual(1.0);
            viewer.geometry = None;
            viewer.zoom_by(1.25, point(px(100.), px(100.)), Duration::ZERO, cx);
            assert!((viewer.scale(viewer.viewport) - 1.25).abs() < 1e-6);
        });
    }

    #[gpui::test]
    fn start_page_stays_painted_while_opening_but_cold_start_keeps_blank(
        cx: &mut gpui::TestAppContext,
    ) {
        let options = tab::tests::test_options();
        let earlier = tempfile::tempdir().unwrap();
        let file = earlier.path().join("earlier.pdf");
        std::fs::write(&file, b"%PDF-1.4\n").unwrap();
        let mut recent = crate::workspace::recent::Recent::load(None, false).unwrap();
        assert!(recent.opened(&file).unwrap());
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::field::install(cx);
            crate::ui::install(cx);
            crate::application::install_test_workspace(cx);
            crate::workspace::session::install(
                None,
                None,
                recent,
                options.clone(),
                (1000.0, 720.0),
                cx,
            );
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            Viewer::new(options.clone(), "tab-start".into(), window, cx)
        });
        // 1. Initial empty tab renders the Start page.
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        assert!(
            cx.debug_bounds("start-page").is_some(),
            "empty tab must render Start page"
        );
        // The canvas behind the page leaves the keyboard to a clicked field.
        let search = cx.debug_bounds("recent-search").unwrap();
        cx.simulate_click(search.center(), gpui::Modifiers::default());
        cx.simulate_input("plan");
        let query = view.read_with(cx, |viewer, cx| viewer.controls.recent_query(cx));
        assert_eq!(query, "plan");
        // 2. While Status::Opening or pending queue is active on a tab that showed Start,
        // the Start page stays painted (no grey blank flash), and after 300ms the
        // opening indicator appears over it.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.status = Status::Opening;
                viewer.options.file = Some(PathBuf::from("/tmp/plan.pdf"));
                viewer.opening_delay.active(true, cx);
                assert!(viewer.keeping_start_while_opening(cx));
                assert!(viewer.opening_in_progress(cx));
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });
        assert!(
            cx.debug_bounds("start-page").is_some(),
            "Start page must stay painted while opening from Start"
        );
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer
                    .opening_delay
                    .force_elapsed_for_test(LOADING_REVEAL_DELAY);
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });
        assert!(cx.debug_bounds("start-page").is_some());
        assert!(cx.debug_bounds("opening-document").is_some());

        // 3. Failure returns to the same Start page cleanly.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.status = Status::Empty;
                viewer.open_error("errors.file.open", viewer.options.file.clone(), cx);
            });
            window.draw(cx).clear(cx);
        });
        assert!(cx.debug_bounds("start-page").is_some());

        // 4. A fresh tab that starts opening immediately (app start / CLI) never showed Start,
        // so it keeps the blank opening look instead of painting the Start page.
        let (cold_view, cold_cx) = cx.add_window_view(|window, cx| {
            let mut viewer = Viewer::new(options.clone(), "tab-cold".into(), window, cx);
            viewer.status = Status::Opening;
            viewer.options.file = Some(PathBuf::from("/tmp/cli.pdf"));
            viewer
        });
        cold_cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert!(!cold_view.read(cx).keeping_start_while_opening(cx));
        });
        assert!(
            cold_cx.debug_bounds("start-page").is_none(),
            "tab opening at app start must not paint Start page"
        );
    }

    #[gpui::test]
    fn start_stays_painted_with_delayed_first_tile_until_first_picture_is_ready(
        cx: &mut gpui::TestAppContext,
    ) {
        let root = crate::store::testing::scratch("start-delayed-first-tile");
        let path = root.join("heavy.pdf");
        std::fs::write(&path, b"%PDF-1.4\n").unwrap();
        let page = sheet(612., 792.);
        let options = tab::tests::test_options();
        let mut recent = crate::workspace::recent::Recent::load(None, false).unwrap();
        assert!(recent.opened(&path).unwrap());
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::field::install(cx);
            crate::ui::install(cx);
            crate::application::install_test_workspace(cx);
            crate::workspace::session::install(
                None,
                None,
                recent,
                options.clone(),
                (1000.0, 720.0),
                cx,
            );
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            Viewer::new(options.clone(), "tab-start-delayed".into(), window, cx)
        });

        // 1. Initial empty tab renders the Start page and can be reused by Recent row,
        //    Open dialog, drop on Start, and Ctrl+O.
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        assert!(cx.debug_bounds("start-page").is_some());
        assert!(cx.read(|cx| view.read(cx).can_reuse_for_open()));
        let hint = cx.debug_bounds("start-hint").expect("hint line");
        let search = cx.debug_bounds("recent-search");

        // 2. Opening completes metadata parse (accept -> Status::Presenting), but the
        //    first page's tiles are delayed: Start must stay painted (never a white page),
        //    while the underlying canvas plans the first page's tiles. Before 300ms, no
        //    loading mark shows.
        cx.update(|window, cx| {
            let opened = cx
                .global::<crate::workspace::session::Session>()
                .readers
                .inert_pdf_pages(path.clone(), vec![page; 4]);
            view.update(cx, |viewer, cx| {
                viewer.accept(opened, cx);
                assert!(matches!(viewer.status, Status::Presenting));
                assert!(viewer.keeping_start_while_opening(cx));
                assert!(viewer.opening_in_progress(cx));
            });
            window.draw(cx).clear(cx);
        });
        assert!(
            cx.debug_bounds("start-page").is_some(),
            "Start must stay painted while Status::Presenting awaits the first tile"
        );
        assert!(
            cx.debug_bounds("opening-document").is_none(),
            "no loading mark before 300ms"
        );
        let planned_keys = cx.read(|cx| view.read(cx).planned.clone());
        assert!(
            !planned_keys.is_empty(),
            "canvas beneath Start must plan the first page's tiles during Status::Presenting"
        );

        // 3. After 300ms with the first tile still delayed: Start stays painted with
        //    one loading mark over it (never a white page with Opening document...).
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer
                    .opening_delay
                    .force_elapsed_for_test(LOADING_REVEAL_DELAY);
                assert!(viewer.keeping_start_while_opening(cx));
                assert!(viewer.opening_indicator_shown(cx));
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });
        assert!(
            cx.debug_bounds("start-page").is_some(),
            "Start must still be painted after 300ms while waiting for the first tile"
        );
        assert_eq!(
            cx.debug_bounds("opening-document"),
            Some(hint),
            "after 300ms the loading line takes the hint's place"
        );
        assert_eq!(cx.debug_bounds("recent-search"), search, "nothing moves");

        // 4. Once the delayed first tiles upload, Start and the loading mark leave on
        //    that exact frame and the painted document takes over.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.upload_planned_tiles_for_test(cx);
                assert!(viewer.opening_page_ready());
            });
            window.draw(cx).clear(cx);
        });
        assert!(
            cx.debug_bounds("start-page").is_none(),
            "Start must leave on the frame the first picture is ready"
        );
        assert!(
            cx.debug_bounds("opening-document").is_none(),
            "loading mark must dismiss on the frame the first picture is ready"
        );
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(matches!(viewer.status, Status::Open));
            assert!(!viewer.keeping_start_while_opening(cx));
            assert!(!viewer.controls.start_page_shown);
        });

        let _ = std::fs::remove_dir_all(root);
    }

    #[gpui::test]
    fn a_document_appears_with_its_first_view_whatever_the_page_list_lacks(
        cx: &mut gpui::TestAppContext,
    ) {
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1000.), px(760.)));
            let rail = Bounds::new(point(px(0.), px(0.)), size(px(260.), px(400.)));
            viewer.status = Status::Presenting;
            viewer.prepare_rail(rail, 1.0, cx);
            viewer.prepare(bounds, 1.0, false, cx);
            assert!(!viewer.rail.wanted().is_empty());

            // Only the view's own tiles arrive.
            let image = page_picture(image::RgbaImage::new(4, 4)).unwrap();
            let ledger = &mut viewer.ledger;
            let tiles = &mut viewer.document.as_mut().unwrap().tiles;
            let mut id = 1;
            while let Some(key) = tiles.next_visible_request(id, ledger) {
                assert!(!viewer.rail.wanted().contains(&key));
                assert!(!tiles.viewport_ready());
                tiles.delivered(id, true, ledger);
                tiles.uploaded(&key, Arc::clone(&image), ledger);
                id += 1;
            }
            assert!(id > 1);
            assert!(!tiles.all_ready(viewer.rail.wanted()));
            assert!(viewer.opening_page_ready());
        });
    }

    #[gpui::test]
    fn an_opening_page_never_swaps_its_number_for_the_opening_indicator(
        cx: &mut gpui::TestAppContext,
    ) {
        tab::tests::with_reader(cx, |viewer, window, cx| {
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1000.), px(760.)));
            viewer.status = Status::Presenting;
            viewer.rested = false;
            // Before 300ms the sheet stays plain: no mark is swapped for another.
            viewer.sync_loading_delays(cx);
            assert!(!viewer.opening_indicator_shown(cx));
            let early = viewer.prepare(bounds, 2.0, false, cx);
            assert!(early.shell_labels.is_empty());

            // After 300ms the opening indicator is the only mark.
            viewer
                .opening_delay
                .force_elapsed_for_test(LOADING_REVEAL_DELAY);
            assert!(viewer.opening_indicator_shown(cx));
            assert!(viewer.opening_indicator(window, cx).is_some());

            // Time spent behind another tab does not count.
            viewer.set_pane_visible(false);
            viewer.set_pane_visible(true);
            viewer.sync_loading_delays(cx);
            assert!(!viewer.opening_indicator_shown(cx));
            viewer
                .opening_delay
                .force_elapsed_for_test(LOADING_REVEAL_DELAY);
            let loading = viewer.prepare(bounds, 2.0, false, cx);
            assert!(
                loading.shell_labels.is_empty(),
                "page number must not paint underneath the opening indicator"
            );

            // When not presenting/opening (e.g. Status::Open scrolling to an unrendered page),
            // opening_indicator is off and the shell page number works as before.
            viewer.status = Status::Open;
            viewer.sync_loading_delays(cx);
            assert!(!viewer.opening_indicator_shown(cx));
            let open_shell = viewer.prepare(bounds, 2.0, false, cx);
            assert_eq!(
                open_shell.shell_labels.first().map(|(_, l)| l.as_ref()),
                Some("1")
            );
        });
    }

    #[gpui::test]
    fn refused_first_page_ends_opening_shows_error_card_and_blocks_default_app_offer(
        cx: &mut gpui::TestAppContext,
    ) {
        tab::tests::with_reader(cx, |viewer, window, cx| {
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1000.), px(760.)));
            viewer.status = Status::Presenting;
            viewer.rested = false;
            viewer.sync_loading_delays(cx);
            viewer
                .opening_delay
                .force_elapsed_for_test(LOADING_REVEAL_DELAY);
            assert!(viewer.opening_indicator_shown(cx));

            let initial = viewer.prepare(bounds, 2.0, false, cx);
            assert!(initial.refused.is_empty());
            let first_key = viewer.planned.first().cloned().expect("planned first tile");
            viewer
                .document
                .as_mut()
                .expect("document")
                .tiles
                .refuse(first_key, crate::engine::Error::new("too-large", "scan"));

            // First paint with the refused page shows the error card and ends Presenting.
            let frame1 = viewer.prepare(bounds, 2.0, false, cx);
            assert_eq!(
                frame1.refused.len(),
                1,
                "error card must be placed for page 1"
            );
            viewer.painted(Vec::new(), !frame1.refused.is_empty(), window, cx);
            assert!(
                matches!(viewer.status, Status::Open),
                "refused first page must leave Status::Presenting"
            );

            // Next render dismisses the opening indicator while keeping the error card.
            viewer.sync_loading_delays(cx);
            assert!(
                !viewer.opening_indicator_shown(cx),
                "opening indicator must not remain over a refused page error card"
            );
            let frame2 = viewer.prepare(bounds, 2.0, false, cx);
            assert_eq!(frame2.refused.len(), 1, "error card must remain visible");
            viewer.painted(Vec::new(), !frame2.refused.is_empty(), window, cx);
            assert!(viewer.rested);
            assert!(
                !viewer.has_rested_document(),
                "default-app offer must not treat a refused page as a shown document"
            );

            // An unavailable DjVu page likewise ends Status::Presenting and keeps has_rested_document false.
            let (mut djvu, _) = Djvu::new(crate::engine::DjvuDocument {
                epoch: 0,
                doc_type: "bundled".into(),
                pages: vec![
                    None,
                    Some(crate::engine::DjvuPageSize {
                        width: 1000,
                        height: 1400,
                        dpi: 300,
                        rotation: 0,
                    }),
                ],
                page_count: 2,
            })
            .expect("djvu with unavailable page 1");
            djvu.refuse(1);
            viewer.document.as_mut().expect("document").source = Source::Djvu(djvu);
            viewer.status = Status::Presenting;
            viewer.rested = false;
            viewer.rested_unavailable = false;
            viewer.painted(Vec::new(), false, window, cx);
            assert!(matches!(viewer.status, Status::Open));
            viewer.sync_loading_delays(cx);
            assert!(!viewer.opening_indicator_shown(cx));
            viewer.painted(Vec::new(), false, window, cx);
            assert!(viewer.rested);
            assert!(
                !viewer.has_rested_document(),
                "default-app offer must not treat an unavailable page as a shown document"
            );
        });
    }

    #[gpui::test]
    fn zoom_6400_on_a0_and_1000_page_document_keeps_exact_hit_selection_and_annotation(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::selection::{layer::PageData, tests::inventory_partial};

        tab::tests::with_reader(cx, |viewer, _, cx| {
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.)));
            // 1. A0 landscape page at 6400% on 2x HiDPI.
            let a0 = sheet(3370.39, 2383.94);
            {
                set_pages(viewer, vec![a0]);
            }
            viewer.zoom = Zoom::Manual(layout::ZOOM_MAX);
            viewer.prepare(bounds, 2.0, false, cx);
            assert_eq!(viewer.zoom_percent(), 6400);
            let geometry = viewer.geometry.clone().unwrap();
            let placed = viewer.place(&geometry, 2.0);
            assert_eq!(placed.len(), 1);
            assert_eq!(placed[0].raster, (431_409, 305_144));
            assert!(!viewer.planned.is_empty());

            // 2. 1000-page document at 6400%, jumped to page 1000:
            // click hit test, text selection, scrollbar, and annotation coordinates stay exact.
            let letter = sheet(612.0, 792.0);
            {
                set_pages(viewer, vec![letter; 1000]);
                let doc = viewer.document.as_mut().unwrap();
                doc.text = Default::default();
            }
            viewer.continuous = true;
            viewer.zoom = Zoom::Manual(layout::ZOOM_MAX);
            viewer.jump(1000);
            viewer.prepare(bounds, 2.0, false, cx);
            assert_eq!(viewer.page, 1000);
            assert_eq!(viewer.zoom_percent(), 6400);
            // Position page 1000 around PDF point (120, 700) in the center of the viewport.
            let geometry = viewer.geometry.clone().unwrap();
            let anchor = Anchor {
                page: 1000,
                page_x_fraction: 120.0 / 612.0,
                page_y_fraction: (792.0 - 700.0) / 792.0,
                viewport_x_fraction: 0.5,
                viewport_y_fraction: 0.5,
                affinity: layout::Affinity::Center,
                row_gap_fraction: None,
                pointer_y: None,
            };
            viewer.scroll = geometry.scroll_for_anchor(&anchor, None);
            viewer.prepare(bounds, 2.0, false, cx);

            let place = viewer
                .document
                .as_ref()
                .unwrap()
                .text
                .placement(1000)
                .expect("page 1000 placement");
            let [a, b, c, d, e, f] = place.matrix;
            let click = point(
                px((a * 120.0 + c * 700.0 + e) as f32),
                px((b * 120.0 + d * 700.0 + f) as f32),
            );
            let hit = viewer.point_hit(click).expect("hit on page 1000 at 6400%");
            assert_eq!(hit.page, 1000);
            assert!(
                (hit.page_point[0] - 120.0).abs() < 0.05
                    && (hit.page_point[1] - 700.0).abs() < 0.05,
                "expected PDF (120, 700), got {:?}",
                hit.page_point
            );

            // Text selection on page 1000 at 6400%.
            {
                let text = &mut viewer.document.as_mut().unwrap().text;
                for read in 1..=4 {
                    if text.request(read, 1000).is_some() {
                        text.receive(read, Some(PageData::Text(inventory_partial())));
                    }
                }
                let start = point(
                    px((a * 110.0 + c * 700.0 + e) as f32),
                    px((b * 110.0 + d * 700.0 + f) as f32),
                );
                let end = point(
                    px((a * 130.0 + c * 700.0 + e) as f32),
                    px((b * 130.0 + d * 700.0 + f) as f32),
                );
                text.begin(start, 1);
                text.extend(end);
                text.release(end);
                assert!(
                    text.has_selection(),
                    "text selection must work on page 1000 at 6400%"
                );
            }
            // Scrollbar at page 1000 stays valid.
            assert!(viewer.scrollbar_at(point(px(1195.0), px(400.0))).is_some());
        });
    }

    #[gpui::test]
    fn class1_old_content_stays_across_jumps_history_and_modal_dialogs(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::workspace::navigation::Step;
        cx.executor().allow_parking();
        // 1. jump_to_page_fraction and Back/Forward navigate must hold the complete frame in single-page mode.
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1000.), px(760.)));
            viewer.continuous = false;
            let key_frame = viewer.prepare(bounds, 1.0, false, cx);
            assert!(key_frame.pages.len() == 1);
            // Seed a complete frame on page 1 so hold_picture has content to keep.
            let doc_id = viewer.document.as_ref().unwrap().id;
            viewer.last_complete_frame = Some(HeldFrame {
                document_id: Some(doc_id),
                zoom: 1.0,
                scale_factor: 1.0,
                origin: (0.0, 0.0),
                keys: Vec::new(),
                places: Vec::new(),
                pages: key_frame.pages.clone(),
                clips: Vec::new(),
                images: Vec::new(),
            });
            viewer.jump_to_page_fraction(3, 0.25, cx);
            assert_eq!(viewer.page, 3);
            assert!(
                viewer.page_turn_hold.is_some(),
                "jump_to_page_fraction to another page must hold the prior picture instead of flashing white"
            );
            // Settle page 3 and navigate Back to page 1.
            viewer.clear_page_turn_hold();
            viewer.last_complete_frame = Some(HeldFrame {
                document_id: Some(doc_id),
                zoom: 1.0,
                scale_factor: 1.0,
                origin: (0.0, 0.0),
                keys: Vec::new(),
                places: Vec::new(),
                pages: key_frame.pages.clone(),
                clips: Vec::new(),
                images: Vec::new(),
            });
            viewer.navigate(Step::Back, cx);
            assert_eq!(viewer.page, 1);
            assert!(
                viewer.page_turn_hold.is_some(),
                "Back navigation to another page must hold the prior picture instead of flashing white"
            );
        });

        // 2. Opening a modal dialog over Settings keeps Settings painted behind the scrim.
        let options = tab::tests::test_options();
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::field::install(cx);
            crate::ui::install(cx);
            crate::application::install_test_workspace(cx);
            crate::workspace::session::install(
                None,
                None,
                crate::workspace::recent::Recent::load(None, false).unwrap(),
                options.clone(),
                (1280.0, 800.0),
                cx,
            );
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            let mut viewer = Viewer::new(options.clone(), "tab-class1-modal".into(), window, cx);
            viewer.open_settings_page(window, cx);
            viewer
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        assert!(cx.debug_bounds("settings-page").is_some());
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_save_log_dialog(window, cx);
            });
            window.draw(cx).clear(cx);
        });
        assert!(
            cx.debug_bounds("settings-page").is_some(),
            "Settings page must stay painted behind a modal dialog scrim instead of blanking to grey"
        );
        let _ = view;
    }

    #[gpui::test]
    fn class2_loading_marks_obey_300ms_delay_and_never_duplicate(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        // 1. DelayedLoading stays hidden before 300ms, shows at 300ms, and obeys NO_LOADING_INDICATORS.
        let mut delay = DelayedLoading::default();
        assert!(!delay.is_shown());
        delay.force_elapsed_for_test(LOADING_REVEAL_DELAY - Duration::from_millis(1));
        assert!(!delay.is_shown());
        delay.force_elapsed_for_test(LOADING_REVEAL_DELAY);
        assert!(delay.is_shown());
        NO_LOADING_INDICATORS.set(true);
        assert!(!delay.is_shown());
        NO_LOADING_INDICATORS.set(false);
        assert!(delay.is_shown());

        // 2. Search loading and tab_busy_shown stay hidden before 300ms and show at 300ms.
        tab::tests::with_reader(cx, |viewer, _, cx| {
            viewer.sync_loading_delays(cx);
            assert!(!viewer.search_loading.is_shown());
            assert!(!viewer.tab_busy_shown(cx));
            viewer.search_loading.active(true, cx);
            assert!(!viewer.search_loading.is_shown());
            viewer
                .search_loading
                .force_elapsed_for_test(LOADING_REVEAL_DELAY);
            assert!(viewer.search_loading.is_shown());
        });

        // Scan opens the ordinary source reader immediately.
        let (_dir, view, cx) = tab::tests::editable_tab("class2-scan-loading", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.toggle_scan(window, cx));
            window.draw(cx).clear(cx);
        });
        assert!(cx.debug_bounds("scan-original").is_some());
    }

    #[gpui::test]
    fn class3_focus_rings_have_unclipped_clearance_across_surfaces_scales_themes_and_locales(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::shell::catalog::{LANGUAGES, Strings, language};
        use crate::ui::tokens;

        // Pick the language with the longest translated UI labels from LANGUAGES.
        let longest_code = LANGUAGES
            .iter()
            .enumerate()
            .max_by_key(|(ix, _)| {
                let s = Strings::new(*ix);
                s.text("toolbar.settings").len()
                    + s.text("pageNumbering.numberPages").len()
                    + s.text("ocr.languagePicker.groups.installed").len()
                    + s.text("annotations.drawThickness").len()
            })
            .expect("LANGUAGES non-empty")
            .1
            .0;

        let matrix = [
            (1.0_f32, false, "en"),
            (1.25_f32, true, "en"),
            (1.5_f32, false, longest_code),
        ];

        // 1. Settings page across scales, themes, and locales.
        let options = tab::tests::test_options();
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::field::install(cx);
            crate::ui::install(cx);
            crate::application::install_test_workspace(cx);
            crate::workspace::session::install(
                None,
                None,
                crate::workspace::recent::Recent::load(None, false).unwrap(),
                options.clone(),
                (1280.0, 800.0),
                cx,
            );
        });
        let (settings_view, settings_cx) = cx.add_window_view(|window, cx| {
            let mut viewer = Viewer::new(options.clone(), "tab-class3-settings".into(), window, cx);
            viewer.open_settings_page(window, cx);
            viewer
        });
        settings_cx.simulate_resize(size(px(1280.0), px(800.0)));
        for (scale, dark, lang_code) in matrix {
            settings_cx.update(|window, cx| {
                cx.update_global::<Settings, _>(|settings, _| {
                    settings.active.dark = dark;
                    settings.active.strings = Strings::new(language(lang_code));
                    settings.active.set_scale_override_for_test(Some(scale));
                });
                settings_view.update(cx, |_, cx| cx.notify());
                window.draw(cx).clear(cx);
                window.draw(cx).clear(cx);
            });
            let ring = px(tokens::FOCUS_RING_WIDTH * scale);
            let grid = settings_cx
                .debug_bounds("settings-grid")
                .expect("settings-grid");
            let general = settings_cx
                .debug_bounds("settings-section-general")
                .expect("settings-section-general");
            assert!(
                general.left() - grid.left() >= ring && grid.right() - general.right() >= ring,
                "settings-grid must clear {ring:?} at scale={scale} dark={dark} lang={lang_code}: grid={grid:?} general={general:?}"
            );
        }
        let _ = settings_view;

        // 2. Sidebar Annotations panel + inspector + Pages numbering form at 100%, 125%, 150%.
        let (dir, view, cx) = tab::tests::editable_tab("class3-sidebar-ocr", cx);
        cx.simulate_resize(size(px(1280.0), px(800.0)));
        view.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            let mut meta = edits.metadata().clone();
            meta.labels = Some(crate::history::metadata::normalize(
                &[],
                viewer.pages().len() as u32,
            ));
            edits.set_metadata(meta).unwrap();
            viewer.commit_edits(edits, cx);
        });
        for (scale, dark, lang_code) in matrix {
            let ring = px(tokens::FOCUS_RING_WIDTH * scale);
            cx.update(|window, cx| {
                cx.update_global::<Settings, _>(|settings, _| {
                    settings.active.dark = dark;
                    settings.active.strings = Strings::new(language(lang_code));
                    settings.active.set_scale_override_for_test(Some(scale));
                });
                view.update(cx, |viewer, cx| {
                    if !viewer.sides.sidebar_open() {
                        viewer.toggle_sidebar(window, cx);
                    }
                    viewer.show_sidebar_panel(tab::Panel::Annotations, window, cx);
                    viewer.arm(editor::Tool::Draw, cx);
                });
                window.draw(cx).clear(cx);
                window.draw(cx).clear(cx);
            });
            let inspector = cx
                .debug_bounds("annotation-inspector-body")
                .expect("annotation-inspector-body");
            let content = cx
                .debug_bounds("annotation-inspector-content")
                .expect("annotation-inspector-content");
            assert!(
                content.left() - inspector.left() >= ring
                    && inspector.right() - content.right() >= px(crate::ui::Scrollbar::width())
                    && content.top() - inspector.top() >= ring,
                "annotation-inspector-body must clear {ring:?} at scale={scale} dark={dark} lang={lang_code}: inspector={inspector:?} content={content:?}"
            );

            // Switch to Pages panel and open Number Pages form.
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.show_sidebar_panel(tab::Panel::Pages, window, cx);
                    if viewer
                        .tab
                        .sidebar
                        .as_ref()
                        .is_none_or(|s| !s.numbering_open)
                    {
                        viewer.toggle_sidebar_numbering(cx);
                    }
                });
                window.draw(cx).clear(cx);
                window.draw(cx).clear(cx);
            });
            let num_body = cx
                .debug_bounds("sidebar-number-pages-body")
                .expect("sidebar-number-pages-body");
            let num_form = cx
                .debug_bounds("sidebar-number-pages-form")
                .expect("sidebar-number-pages-form");
            assert!(
                num_form.left() - num_body.left() >= ring
                    && num_body.right() - num_form.right() >= ring
                    && num_form.top() - num_body.top() >= ring,
                "sidebar-number-pages-body must clear {ring:?} at scale={scale} dark={dark} lang={lang_code}: body={num_body:?} form={num_form:?}"
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn cold_1100_percent_page_keeps_whole_underlay_through_zoom_grace(
        cx: &mut gpui::TestAppContext,
    ) {
        for policy in [
            crate::ledger::Policy::CONSTRAINED,
            crate::ledger::Policy::for_memory(Some(8 << 30)),
        ] {
            tab::tests::with_reader(cx, |viewer, _, cx| {
                // No fit-size pixels were rendered earlier. Start with a fresh cache at 1100%.
                close_tiles(viewer);
                set_pages(viewer, vec![sheet(600., 800.)]);
                viewer.ledger = crate::ledger::Pool::new(policy).join();
                viewer.planned.clear();
                viewer.ahead.clear();
                viewer.view_mode = layout::ViewMode::Single;
                viewer.continuous = false;
                viewer.zoom = Zoom::Manual(11.);
                let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(900.)));
                viewer.prepare(bounds, 1., false, cx);
                let (base, mut generation) = {
                    let doc = viewer.document.as_ref().unwrap();
                    assert_eq!(doc.tiles.base_plan().len(), 1);
                    let base = doc.tiles.base_plan()[0].clone();
                    assert_eq!(
                        base.raster.0.max(base.raster.1),
                        if policy.read_ahead { 2048 } else { 1024 }
                    );
                    (base, 1)
                };
                // The inert test reader answers only visible tiles until the optional request.
                deliver_tiles(viewer, &mut generation);
                let sharp_frame = viewer.prepare(bounds, 1., false, cx);
                assert!(!sharp_frame.waiting);
                let painted = keys_of(&sharp_frame);
                let _ = viewer.retire_painted_tiles(&painted, cx);
                {
                    let doc = viewer.document.as_mut().unwrap();
                    assert_eq!(doc.tiles.next_base_request(generation), Some(base.clone()));
                    assert_eq!(
                        doc.tiles.delivered(generation, true, &mut viewer.ledger),
                        Delivery::Ready(base.clone())
                    );
                    doc.tiles.uploaded(
                        &base,
                        Arc::new(RenderImage::new([image::Frame::new(
                            image::RgbaImage::new(4, 4),
                        )])),
                        &mut viewer.ledger,
                    );
                    generation += 1;
                }
                let sharp_frame = viewer.prepare(bounds, 1., false, cx);
                assert!(
                    !sharp_frame
                        .images
                        .iter()
                        .any(|(_, _, key)| key.as_ref() == Some(&base))
                );
                let held_before = shown(&sharp_frame);
                viewer.zoom_by(1. / 11., bounds.center(), ZOOM_GRACE, cx);
                let pending = viewer.prepare(bounds, 1., false, cx);
                assert_ne!(shown(&pending), held_before);
                assert!(
                    pending
                        .images
                        .iter()
                        .any(|(_, _, key)| key.as_ref() == Some(&base))
                );
                deliver_tiles(viewer, &mut generation);
                let done = viewer.prepare(bounds, 1., false, cx);
                assert!(!done.waiting);
                assert_ne!(shown(&done), held_before);
                assert!(
                    !done
                        .images
                        .iter()
                        .any(|(_, _, key)| key.as_ref() == Some(&base))
                );
            });
        }
    }

    #[gpui::test]
    fn class4_whole_page_base_survives_revision_rotation_and_scan_rail_fades_stretched(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::ledger::{Ledger, Policy};
        use crate::tiles::{PageReveal, TileKey, Tiles};

        // 1. A whole-page base from a prior revision OR prior rotation still backs a partial
        // zoomed-in stand-in when zooming out instead of painting a partial patch on white paper.
        for (base_rev, base_rot, partial_rev, partial_rot, target_rev, target_rot) in [
            ("r1", 0u16, "r2", 0u16, "r2", 0u16),
            ("r1", 0u16, "r1", 90u16, "r1", 90u16),
        ] {
            let mut ledger = Ledger::new(Policy::CONSTRAINED);
            let mut tiles: Tiles<u32> = Tiles::default();
            let whole = TileKey {
                document: 1,
                page: 1,
                revision: Arc::from(base_rev),
                exact_placement: false,
                appearance: 0,
                rotation: base_rot,
                scale: 1000,
                raster: (600, 800),
                rect: [0, 0, 600, 800],
            };
            tiles.plan(vec![whole.clone()], &mut ledger);
            let _ = tiles.next_request(1, &ledger);
            let _ = tiles.delivered(1, true, &mut ledger);
            tiles.uploaded(&whole, 10, &mut ledger);
            tiles.painted(&whole, &mut ledger);
            tiles.frame_painted(&mut ledger);

            // Zoom in: only a partial corner tile is rendered at the new revision/rotation.
            let partial = TileKey {
                document: 1,
                page: 1,
                revision: Arc::from(partial_rev),
                exact_placement: false,
                appearance: 0,
                rotation: partial_rot,
                scale: 4000,
                raster: (2400, 3200),
                rect: [0, 0, 512, 512],
            };
            tiles.plan(vec![partial.clone()], &mut ledger);
            let _ = tiles.next_request(2, &ledger);
            let _ = tiles.delivered(2, true, &mut ledger);
            tiles.uploaded(&partial, 20, &mut ledger);
            tiles.painted(&partial, &mut ledger);
            tiles.frame_painted(&mut ledger);

            // Zoom out to a new whole-page target while its tiles are still pending.
            let target = TileKey {
                document: 1,
                page: 1,
                revision: Arc::from(target_rev),
                exact_placement: false,
                appearance: 0,
                rotation: target_rot,
                scale: 1200,
                raster: (720, 960),
                rect: [0, 0, 720, 960],
            };
            tiles.plan(vec![target.clone()], &mut ledger);
            let page_keys = [target.clone()];
            let PageReveal::StandIns(stand_ins) = tiles.reveal_page(&target, &page_keys) else {
                panic!("expected StandIns while target is pending");
            };
            let ids: Vec<u32> = stand_ins.iter().map(|(_, v)| **v).collect();
            assert_eq!(
                ids,
                vec![10, 20],
                "whole-page base (10) must paint beneath partial stand-in (20) across revision/rotation change"
            );
        }

        // 2. Scan Cleanup thumbnail rail keeps stretched thumbnails across widening and fades them cleanly.
        let narrow = Bounds::new(point(px(0.), px(0.)), size(px(180.), px(600.)));
        let wide = Bounds::new(point(px(0.), px(0.)), size(px(360.), px(600.)));
        let deliver_all_rail = |viewer: &mut Viewer, mut seq: u64, px_size: u32| {
            let doc = viewer.document.as_mut().unwrap();
            while let Some(k) = doc.tiles.next_rail_request(seq, &viewer.ledger) {
                let _ = doc.tiles.delivered(seq, true, &mut viewer.ledger);
                let img = page_picture(image::RgbaImage::new(px_size, px_size)).unwrap();
                doc.tiles.uploaded(&k, img, &mut viewer.ledger);
                doc.tiles.painted(&k, &mut viewer.ledger);
                seq += 1;
            }
        };
        tab::tests::with_reader(cx, |viewer, _, cx| {
            viewer.prepare_scan_rail(narrow, 2.0, cx);
            let narrow_key = viewer.scan.rail.items[0].key.clone().unwrap();
            deliver_all_rail(viewer, 300, 4);
            assert!(viewer.fade_scan_rail(2.0, cx).is_empty());
            assert!(viewer.scan.rail.stretched.is_empty());

            // Widen rail: narrow thumbnails are stretched and retained in scan.rail.stretched.
            viewer.prepare_scan_rail(wide, 2.0, cx);
            let wide_key = viewer.scan.rail.items[0].key.clone().unwrap();
            assert_ne!(wide_key.raster, narrow_key.raster);
            assert!(viewer.fade_scan_rail(2.0, cx).is_empty());
            assert!(
                !viewer.scan.rail.stretched.is_empty(),
                "widening scan rail must hold stretched thumbnail until sharp replacement arrives"
            );
            let held = Arc::clone(&viewer.scan.rail.stretched.get_mut(1).unwrap().images[0].1);
            assert!(viewer.holds_picture(&held));

            // Deliver sharp wide thumbnails: fade starts cleanly and completes after SHARPEN_FADE.
            deliver_all_rail(viewer, 400, 8);
            let visible_count = viewer
                .scan
                .rail
                .items
                .iter()
                .filter(|item| item.visible)
                .count();
            let start_fade = viewer.fade_scan_rail(2.0, cx);
            assert_eq!(start_fade.len(), visible_count);
            assert!(start_fade.iter().all(|(op, _)| *op == 1.0));
            cx.background_executor().advance_clock(SHARPEN_FADE);
            assert!(viewer.fade_scan_rail(2.0, cx).is_empty());
            assert!(viewer.scan.rail.stretched.is_empty());
            viewer.retire_stretched();
            assert!(!viewer.holds_picture(&held));
        });
    }

    #[test]
    fn class5_arbitrary_limits_are_raised_and_shared_across_surfaces() {
        use crate::layout::{ZOOM_MAX, ZOOM_MIN};
        use crate::scan::settings::MARGIN_MAX_MM;
        use crate::shell::settings::{
            ASSISTANT_WIDTH_MAX, AnnotationStyles, PANEL_WIDTH_MAX, SIDEBAR_WIDTH_MAX,
            STROKE_WIDTH_MAX, STROKE_WIDTH_MIN, TEXT_SIZE_MAX, TEXT_SIZE_MIN,
        };
        use crate::workspace::{navigation, recent};

        // 1. Annotation style ranges match native/pdf-page-ops instead of arbitrary small caps.
        assert_eq!((TEXT_SIZE_MIN, TEXT_SIZE_MAX), (4.0, 512.0));
        assert_eq!((STROKE_WIDTH_MIN, STROKE_WIDTH_MAX), (0.5, 200.0));
        let wide_styles = AnnotationStyles {
            ink_thickness: 64.0,
            text_size: 240.0,
            shape_stroke_width: 32.0,
            ..AnnotationStyles::default()
        }
        .normalized();
        assert_eq!(wide_styles.ink_thickness, 64.0);
        assert_eq!(wide_styles.text_size, 240.0);
        assert_eq!(wide_styles.shape_stroke_width, 32.0);
        assert_eq!(styles::TEXT_SIZE.min, TEXT_SIZE_MIN);
        assert_eq!(styles::TEXT_SIZE.max, TEXT_SIZE_MAX);

        // 2. All docked side panels share PANEL_WIDTH_MAX = 1200 and wide thumbnail raster caps.
        assert_eq!(
            crate::shell::settings::clamp_panel_width(
                Some(1150.0),
                crate::shell::settings::SIDEBAR_WIDTH_MIN,
                SIDEBAR_WIDTH_MAX,
                crate::shell::settings::SIDEBAR_WIDTH_DEFAULT,
            ),
            1150.0
        );
        assert_eq!(SIDEBAR_WIDTH_MAX, PANEL_WIDTH_MAX);
        assert_eq!(ASSISTANT_WIDTH_MAX, PANEL_WIDTH_MAX);
        assert_eq!(review::REVIEW_WIDTH_MAX, PANEL_WIDTH_MAX as f32);
        assert!(thumbnails::raster_width_bucket(900.0, 2.0) <= thumbnails::MAX_THUMBNAIL_RASTER_PX);

        // 3. Scan Cleanup preview shares the reader's zoom range (10%..=6400%).
        assert_eq!(crate::layout::clamp_manual_zoom(48.0), 48.0);
        assert_eq!(ZOOM_MIN, 0.1);
        assert_eq!(ZOOM_MAX, 64.0);

        // 4. Recent Files, Back/Forward history, and Scan Cleanup margins exceed their old caps.
        assert!(std::hint::black_box(recent::LIMIT) >= 50);
        assert!(std::hint::black_box(navigation::MAX_ENTRIES) >= 200);
        assert_eq!(80.0_f64.clamp(0.0, MARGIN_MAX_MM), 80.0);
    }

    #[gpui::test]
    fn xyz_with_null_left_keeps_the_narrow_landing_beside_a_wider_page(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::selection::layer::{Destination, LinkTarget};
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let page = |w, h| PageBox {
                view_box: [0., 0., w, h],
                rotation: 0,
                user_unit: 1.,
            };
            close_tiles(viewer);
            set_pages(
                viewer,
                vec![page(2600., 1200.), page(140., 100.), page(520., 1200.)],
            );
            viewer.geometry = None;
            viewer.continuous = true;
            viewer.view_mode = layout::ViewMode::Single;
            viewer.zoom = Zoom::Manual(2.);
            viewer.ledger = Pool::for_memory(Some(8 << 30)).join();
            let area = Bounds::new(point(px(0.), px(0.)), size(px(900.), px(650.)));
            viewer.prepare(area, 1., false, cx);
            viewer.scroll_by(1500., 0.);
            viewer.prepare(area, 1., false, cx);
            let geometry = viewer.geometry.as_ref().unwrap();
            let scroll = geometry.scroll_for_anchor(&Anchor::page_start(2), None);
            let target = viewer
                .visible_keys(&viewer.place_at(geometry, scroll, 1.), false)
                .into_iter()
                .find(|k| k.page == 2)
                .unwrap();
            let tiles = &mut viewer.document.as_mut().unwrap().tiles;
            tiles.plan_ahead(vec![], vec![target.clone()], &mut viewer.ledger);
            assert_eq!(
                tiles.next_ahead_request(1001, &viewer.ledger),
                Some(target.clone())
            );

            let dest = Destination::bookmark(&json!({"kind":"XYZ","coordinates":[null,100.,null]}));
            viewer.activate_link(LinkTarget::Page(2, dest), "keyboard", cx);
            let g = viewer.geometry.as_ref().unwrap();
            assert_eq!(
                g.visibility(g.settled(viewer.scroll), 0.).range,
                Some((2, 3))
            );
            let tiles = &mut viewer.document.as_mut().unwrap().tiles;
            assert_eq!(
                tiles.delivered(1001, true, &mut viewer.ledger),
                Delivery::Ready(target)
            );
        });
    }

    #[gpui::test]
    fn two_turns_use_the_original_read_ahead_even_when_the_middle_page_is_late(
        cx: &mut gpui::TestAppContext,
    ) {
        for continuous in [false, true] {
            tab::tests::with_reader(cx, |viewer, _, cx| {
                close_tiles(viewer);
                set_pages(viewer, vec![sheet(400., 480.); 5]);
                viewer.ledger = Pool::for_memory(Some(8 << 30)).join();
                viewer.continuous = continuous;
                viewer.view_mode = layout::ViewMode::Single;
                viewer.zoom = Zoom::Manual(1.);
                let area = Bounds::new(point(px(0.), px(0.)), size(px(440.), px(450.)));
                viewer.jump(1);
                viewer.turn(true);
                viewer.prepare(area, 1., false, cx);
                deliver_tiles(viewer, &mut 100);
                let doc = viewer.document.as_mut().unwrap();
                let (wake, _asked) = std::sync::mpsc::sync_channel(1);
                doc.reader = reader::Reader::stopped(doc.grant.clone(), doc.pages.clone(), wake);
                doc.session = doc.reader.subscribe().0;
                let reader = doc.reader.clone();
                doc.text = crate::selection::layer::Layer::default();
                viewer.send_requests(cx);
                let (key, id) = tiles_of(viewer)
                    .in_flight_entries()
                    .into_iter()
                    .find(|(key, _)| key.page == 4)
                    .expect("both following pages fit in the two read-ahead slots");
                for _ in 0..2 {
                    viewer.turn(true);
                    viewer.prepare(area, 1., false, cx);
                    assert!(reader.queued_tiles().contains(&(4, false)));
                }
                let doc = viewer.document.as_mut().unwrap();
                assert_eq!(
                    doc.tiles.delivered(id, true, &mut viewer.ledger),
                    Delivery::Ready(key)
                );
            });
        }
    }

    /// The cells of a row are on their way when a restart drops its request.
    #[gpui::test]
    fn cells_that_come_after_a_restart_leave_the_new_requests_alone(cx: &mut gpui::TestAppContext) {
        tab::tests::with_reader(cx, |viewer, _, cx| {
            close_tiles(viewer);
            set_pages(viewer, vec![sheet(1200., 480.); 5]);
            viewer.ledger = Pool::for_memory(Some(8 << 30)).join();
            viewer.continuous = true;
            viewer.view_mode = layout::ViewMode::Single;
            viewer.zoom = Zoom::Manual(1.);
            let area = Bounds::new(point(px(0.), px(0.)), size(px(1240.), px(450.)));
            viewer.jump(1);
            viewer.turn(true);
            viewer.prepare(area, 1., false, cx);
            deliver_tiles(viewer, &mut 100);
            let doc = viewer.document.as_mut().unwrap();
            let document = doc.id;
            let (wake, _asked) = std::sync::mpsc::sync_channel(1);
            doc.reader = reader::Reader::stopped(doc.grant.clone(), doc.pages.clone(), wake);
            doc.session = doc.reader.subscribe().0;
            doc.text = crate::selection::layer::Layer::default();
            viewer.send_requests(cx);
            let sent = tiles_of(viewer).in_flight_entries();
            let row: Vec<_> = sent.iter().filter(|(_, id)| *id == sent[0].1).collect();
            assert_eq!(row.len(), 3, "{sent:?}");
            let arrive = |viewer: &mut Viewer, sent: &(TileKey, u64), cx: &mut Context<Viewer>| {
                let (key, generation) = sent;
                let [_, _, width, height] = key.rect;
                let tile = crate::engine::Tile {
                    generation: *generation,
                    width,
                    height,
                    reused: false,
                    fonts: None,
                    pixels: vec![255; (width * height * 4) as usize],
                };
                let kind = reader::RequestKind::Tile;
                answer(viewer, document, kind, Ok(Reply::Tile(tile)), cx);
            };
            arrive(viewer, row[0], cx);
            viewer.restart("a request could not be sent");
            let (visible, ahead) = (viewer.planned.clone(), viewer.ahead.clone());
            let doc = viewer.document.as_mut().unwrap();
            doc.tiles.plan_ahead(visible, ahead, &mut viewer.ledger);
            let asked = doc.tiles.next_ahead_request(900, &viewer.ledger).unwrap();
            for &cell in &row[1..] {
                arrive(viewer, cell, cx);
            }
            assert_eq!(tiles_of(viewer).in_flight_entries(), [(asked, 900)]);
        });
    }

    #[gpui::test]
    fn continuous_turn_withdraws_passed_work_before_layout_and_keeps_overlapping_pages(
        cx: &mut gpui::TestAppContext,
    ) {
        tab::tests::with_reader(cx, |viewer, _, cx| {
            close_tiles(viewer);
            let page = |height| PageBox {
                view_box: [0., 0., 480., height],
                rotation: 0,
                user_unit: 1.,
            };
            set_pages(viewer, vec![page(1702.), page(250.), page(1702.)]);
            let doc = viewer.document.as_mut().unwrap();
            let (wake, _asked) = std::sync::mpsc::sync_channel(1);
            doc.reader = reader::Reader::stopped(doc.grant.clone(), doc.pages.clone(), wake);
            doc.session = doc.reader.subscribe().0;
            let reader = doc.reader.clone();
            viewer.ledger = Pool::for_memory(Some(8 << 30)).join();
            viewer.geometry = None;
            viewer.continuous = true;
            viewer.view_mode = layout::ViewMode::Single;
            viewer.zoom = Zoom::Manual(1.);
            let area = Bounds::new(point(px(0.), px(0.)), size(px(900.), px(650.)));
            viewer.prepare(area, 1., false, cx);
            assert_eq!(reader.queued_tiles(), vec![(1, false); 2]);

            // A reply in the gap before paint must not refill the old plan.
            viewer.turn(true);
            viewer.send_requests(cx);
            assert!(reader.queued_tiles().is_empty());
            viewer.prepare(area, 1., false, cx);
            let queued = reader.queued_tiles();
            assert!(queued.contains(&(2, false)) && queued.contains(&(3, false)));

            viewer.turn(true);
            assert_eq!(reader.queued_tiles(), vec![(3, false)]);
            // Reversing before paint lands on the short page with page 3 still visible.
            viewer.turn(false);
            assert_eq!(reader.queued_tiles(), vec![(3, false)]);
            viewer.turn(false);
            assert!(reader.queued_tiles().is_empty());
        });
    }

    #[gpui::test]
    fn paged_turn_immediately_invalidates_old_plan_and_allows_new_visible_requests(
        cx: &mut gpui::TestAppContext,
    ) {
        // Reuse the fixture that keeps the visible requests unanswered.
        crate::store::drill::testing::let_time_pass();
        let dir = crate::store::testing::scratch("paged-turn");
        tab::tests::install(cx, Some(dir.clone()), None);
        let path = dir.join("paged-turn.pdf");
        std::fs::write(&path, b"%PDF-1.4\n").unwrap();
        let (wake, _wake_rx) = std::sync::mpsc::sync_channel(1);
        let page = PageBox {
            view_box: [0.0, 0.0, 612.0, 792.0],
            user_unit: 1.0,
            rotation: 0,
        };
        let (view, cx) = cx.add_window_view(|window, cx| {
            Viewer::new(tab::tests::test_options(), "paged-turn".into(), window, cx)
        });
        let _opened = cx.update(|_, cx| {
            let readers = cx
                .global::<crate::workspace::session::Session>()
                .readers
                .clone();
            readers.unanswered_pdf_pages(path.clone(), vec![page; 5], wake)
        });
        view.update(cx, |viewer, cx| {
            viewer.open_path(path.clone(), cx);
        });
        cx.run_until_parked();
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(900.)));

        // Plan page 1 and dispatch its initial visible tiles (filling policy.in_flight).
        view.update(cx, |viewer, cx| {
            viewer.continuous = false;
            viewer.zoom = Zoom::Manual(2.0);
            viewer.prepare(bounds, 1.0, false, cx);
            let doc = viewer.document.as_ref().unwrap();
            assert!(doc.tiles.visible_in_flight_len() > 0);
            assert!(!doc.tiles.needs_plan());
            assert!(doc.reader.active_requests() > 0);

            // Turning in paged mode immediately invalidates the old plan and
            // withdraws page 1's queued requests before prepare() runs.
            viewer.turn(true);
            let doc = viewer.document.as_ref().unwrap();
            assert_eq!(viewer.page, 2);
            assert!(doc.tiles.needs_plan());
            assert_eq!(doc.tiles.visible_in_flight_len(), 0);
            assert_eq!(doc.reader.queued_tiles(), Vec::<(u32, bool)>::new());

            // The next frame plans page 2 and immediately dispatches its visible
            // tiles even while page 1's abandoned entries remain accounted for.
            viewer.prepare(bounds, 1.0, false, cx);
            let doc = viewer.document.as_ref().unwrap();
            assert!(!doc.tiles.needs_plan());
            assert!(doc.tiles.visible_in_flight_len() > 0);
            let queued = doc.reader.queued_tiles();
            assert!(
                !queued.is_empty() && queued.iter().all(|(p, preview)| *p == 2 && !preview),
                "expected visible page 2 tiles queued immediately, got {queued:?}"
            );
        });
        crate::store::drill::testing::clear();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn rapid_paged_reversal_re_requests_page_a_without_waiting_for_abandoned_slots(
        cx: &mut gpui::TestAppContext,
    ) {
        crate::store::drill::testing::let_time_pass();
        for plan_b in [false, true] {
            let label = if plan_b {
                "rapid-reversal-with-b-planned"
            } else {
                "rapid-reversal-no-b-frame"
            };
            let dir = crate::store::testing::scratch(label);
            tab::tests::install(cx, Some(dir.clone()), None);
            let path = dir.join(format!("{label}.pdf"));
            std::fs::write(&path, b"%PDF-1.4\n").unwrap();
            let (wake, _wake_rx) = std::sync::mpsc::sync_channel(8);
            let page = PageBox {
                view_box: [0.0, 0.0, 612.0, 792.0],
                user_unit: 1.0,
                rotation: 0,
            };
            let (view, cx) = cx.add_window_view(|window, cx| {
                Viewer::new(tab::tests::test_options(), label.into(), window, cx)
            });
            let _opened = cx.update(|_, cx| {
                let readers = cx
                    .global::<crate::workspace::session::Session>()
                    .readers
                    .clone();
                readers.unanswered_pdf_pages(path.clone(), vec![page; 5], wake)
            });
            view.update(cx, |viewer, cx| {
                viewer.open_path(path.clone(), cx);
            });
            cx.run_until_parked();
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(900.)));

            // Fill all visible in-flight slots on page A (page 1).
            let (abandoned_a_gens, initial_pid, abandoned_gate, abandoned_worker) =
                view.update(cx, |viewer, cx| {
                    viewer.continuous = false;
                    viewer.zoom = Zoom::Manual(2.0);
                    viewer.prepare(bounds, 1.0, false, cx);
                    let policy_in_flight = viewer.ledger.policy().in_flight.clamp(1, 2);
                    let doc = viewer.document.as_ref().unwrap();
                    let initial_entries = doc.tiles.in_flight_entries();
                    assert_eq!(
                        doc.tiles.visible_in_flight_len(),
                        policy_in_flight,
                        "{label}: all in-flight slots for page A must be decoding"
                    );
                    assert!(
                        initial_entries.iter().all(|(key, _)| key.page == 1),
                        "{label}: initial decoding slots must belong to page A"
                    );
                    let abandoned_a_gens: Vec<u64> =
                        initial_entries.iter().map(|(_, id)| *id).collect();
                    let initial_pid = doc.session.process_id();
                    // Hold a real barrier representing the still-running abandoned decodes;
                    // page A must become sharp before this barrier is ever released.
                    let abandoned_gate = Arc::new(std::sync::Barrier::new(2));
                    let worker_gate = Arc::clone(&abandoned_gate);
                    let worker_gens = abandoned_a_gens.clone();
                    let worker = std::thread::spawn(move || {
                        worker_gate.wait();
                        worker_gens
                    });
                    (abandoned_a_gens, initial_pid, abandoned_gate, worker)
                });

            // A -> B (optionally preparing B) -> A, then prepare A while the
            // abandoned requests stay blocked behind `abandoned_gate`.
            let abandoned_b_gens = view.update(cx, |viewer, cx| {
                viewer.turn(true);
                assert_eq!(viewer.page, 2);
                assert_eq!(
                    viewer.engine_asks(cx).pages,
                    viewer.ledger.policy().in_flight.max(1)
                );
                let mut abandoned_b_gens = Vec::new();
                if plan_b {
                    viewer.prepare(bounds, 1.0, false, cx);
                    let doc = viewer.document.as_ref().unwrap();
                    assert!(
                        doc.tiles.visible_in_flight_len() > 0,
                        "{label}: B must dispatch visible tiles when planned"
                    );
                    abandoned_b_gens = doc
                        .tiles
                        .in_flight_entries()
                        .into_iter()
                        .filter(|(key, _)| key.page == 2)
                        .map(|(_, id)| id)
                        .collect();
                    assert!(!abandoned_b_gens.is_empty());
                }
                viewer.turn(false);
                assert_eq!(viewer.page, 1);
                viewer.prepare(bounds, 1.0, false, cx);

                assert!(
                    viewer.health.problem.is_none(),
                    "{label}: rapid reversal must not record a fault/restart"
                );
                let doc = viewer.document.as_ref().unwrap();
                assert_eq!(
                    doc.session.process_id(),
                    initial_pid,
                    "{label}: rapid reversal must not restart the reader session"
                );
                assert!(
                    doc.tiles.visible_in_flight_len() > 0,
                    "{label}: page A must immediately admit fresh requests without waiting for abandoned work"
                );
                let queued = doc.reader.queued_tiles();
                assert!(
                    !queued.is_empty() && queued.iter().all(|(p, preview)| *p == 1 && !preview),
                    "{label}: reader must immediately receive fresh visible tiles for page A, got {queued:?}"
                );
                let fresh_gens: Vec<u64> = doc
                    .tiles
                    .in_flight_entries()
                    .into_iter()
                    .filter(|(key, id)| key.page == 1 && !abandoned_a_gens.contains(id))
                    .map(|(_, id)| id)
                    .collect();
                assert!(
                    !fresh_gens.is_empty(),
                    "{label}: page A must be assigned fresh request generations"
                );

                // Complete all fresh visible tiles of page A while `abandoned_gate`
                // has NOT been released yet: page A must become completely sharp.
                for _ in 0..32 {
                    let pending_fresh: Vec<(TileKey, u64)> = tiles_of(viewer).in_flight_entries()
                        .into_iter()
                        .filter(|(key, id)| {
                            key.page == 1
                                && !abandoned_a_gens.contains(id)
                                && !abandoned_b_gens.contains(id)
                        })
                        .collect();
                    if pending_fresh.is_empty() {
                        break;
                    }
                    let doc = viewer.document.as_mut().unwrap();
                    for (key, id) in pending_fresh {
                        assert_eq!(
                            doc.tiles.delivered(id, true, &mut viewer.ledger),
                            tiles::Delivery::Ready(key.clone()),
                            "{label}: fresh generation {id} for page A must deliver ready"
                        );
                        let img = page_picture(image::RgbaImage::new(4, 4)).unwrap();
                        doc.tiles.uploaded(&key, img, &mut viewer.ledger);
                    }
                    viewer.send_requests(cx);
                }
                let doc = viewer.document.as_ref().unwrap();
                let vp = doc.tiles.viewport_plan().to_vec();
                assert!(!vp.is_empty());
                assert!(
                    matches!(
                        doc.tiles.reveal_page(&vp[0], &vp),
                        tiles::PageReveal::Complete(ref imgs) if imgs.len() == vp.len()
                    ),
                    "{label}: page A must become sharp before abandoned requests are released"
                );
                assert_eq!(
                    doc.session.process_id(),
                    initial_pid,
                    "{label}: completing page A must not restart the reader session"
                );
                abandoned_b_gens
            });

            // Now release the barrier for the abandoned requests and feed any late
            // cancellations: page A must stay sharp and no leases may leak.
            abandoned_gate.wait();
            let late_gens = abandoned_worker.join().unwrap();
            view.update(cx, |viewer, _cx| {
                let doc = viewer.document.as_mut().unwrap();
                for id in late_gens.into_iter().chain(abandoned_b_gens) {
                    let _ = doc.tiles.cancelled(id, &mut viewer.ledger);
                }
                let vp = doc.tiles.viewport_plan().to_vec();
                assert!(
                    matches!(
                        doc.tiles.reveal_page(&vp[0], &vp),
                        tiles::PageReveal::Complete(ref imgs) if imgs.len() == vp.len()
                    ),
                    "{label}: late abandoned cancellations must not disturb sharp page A"
                );
                assert_eq!(doc.tiles.in_flight_len(), 0);
                doc.tiles.close(&mut viewer.ledger);
                let _ = doc.tiles.frame_painted(&mut viewer.ledger);
                let _ = doc.tiles.frame_painted(&mut viewer.ledger);
                assert!(viewer.ledger.is_empty(), "{label}: no leases may leak");
            });
            let _ = std::fs::remove_dir_all(dir);
        }
        crate::store::drill::testing::clear();
    }

    #[gpui::test]
    fn quiet_mode_does_not_suppress_demotion_of_existing_zoom_hold(cx: &mut gpui::TestAppContext) {
        let mut generation = 1;
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.)));
        tab::tests::with_reader(cx, |viewer, _, cx| {
            viewer.zoom = Zoom::Manual(1.0);
            viewer.prepare(bounds, 2.0, false, cx);
            deliver_tiles(viewer, &mut generation);
            let frame1 = viewer.prepare(bounds, 2.0, false, cx);
            let keys1 = keys_of(&frame1);
            let _ = viewer.retire_painted_tiles(&keys1, cx);
            assert!(viewer.last_complete_frame.is_some());

            // Start an interactive zoom hold, then enter quiet mode.
            viewer.zoom_to(Zoom::Manual(2.0), viewer.centre());
            assert!(viewer.zoom_hold_before().is_some());
            viewer.quiet.on = true;

            // A page turn while quiet is active must still demote the existing zoom hold.
            viewer.hold_for_jump(2);
            assert!(
                viewer.zoom_hold_before().is_none(),
                "quiet mode must not suppress demotion of an existing zoom hold"
            );
            assert!(
                viewer
                    .page_turn_hold
                    .as_ref()
                    .is_some_and(|h| !h.interactive()),
                "demoted hold must be a non-interactive bounded turn hold"
            );

            // With no existing hold, quiet mode still prevents creating a new turn hold.
            viewer.clear_page_turn_hold();
            viewer.zoom = Zoom::Manual(1.0);
            viewer.prepare(bounds, 2.0, false, cx);
            deliver_tiles(viewer, &mut generation);
            let frame2 = viewer.prepare(bounds, 2.0, false, cx);
            let keys2 = keys_of(&frame2);
            let _ = viewer.retire_painted_tiles(&keys2, cx);
            assert!(viewer.last_complete_frame.is_some());

            viewer.quiet.on = true;
            viewer.hold_for_jump(2);
            assert!(
                viewer.page_turn_hold.is_none(),
                "quiet mode must still prevent creating a brand-new turn hold"
            );
        });
    }

    #[gpui::test]
    fn facing_4k_fullscreen_and_fit_views_succeed_under_constrained_memory(
        cx: &mut gpui::TestAppContext,
    ) {
        let windowed = Bounds::new(point(px(0.), px(0.)), size(px(1280.), px(800.)));
        let fullscreen_4k = Bounds::new(point(px(0.), px(0.)), size(px(1920.), px(1080.)));
        let a4 = sheet(595.0, 842.0);
        let floor_policy = crate::ledger::Policy {
            cpu_bytes: crate::ledger::FLOOR,
            gpu_bytes: crate::ledger::FLOOR,
            ..crate::ledger::Policy::CONSTRAINED
        };
        for (label, policy) in [
            ("constrained-96mib", crate::ledger::Policy::CONSTRAINED),
            ("floor-48mib", floor_policy),
        ] {
            tab::tests::with_reader(cx, |viewer, _, cx| {
                let mut generation = 1;
                {
                    let doc = viewer.document.as_mut().unwrap();
                    doc.tiles.close(&mut viewer.ledger);
                    doc.pages = vec![a4; 20];
                    doc.pages_generation = doc.pages_generation.wrapping_add(1);
                }
                for _ in 0..3 {
                    viewer.retire_painted_tiles(&[], cx);
                }
                let pool = crate::ledger::Pool::new(policy);
                viewer.ledger = pool.join();

                // Settle windowed Facing Pages at Fit Width on a spread boundary (4 pages visible).
                viewer.continuous = true;
                viewer.view_mode = layout::ViewMode::Facing;
                viewer.zoom = Zoom::FitWidth;
                let _ = viewer.prepare(windowed, 2.0, false, cx);
                if let Some(g) = viewer.geometry.as_ref()
                    && let Some(r) = g.page_rects.get(2)
                {
                    viewer.scroll.top = (r.top + r.height * 0.5).max(0.0);
                }
                let _ = viewer.prepare(windowed, 2.0, false, cx);
                deliver_tiles(viewer, &mut generation);
                let win_frame = viewer.prepare(windowed, 2.0, false, cx);
                let win_keys = keys_of(&win_frame);
                assert!(!win_keys.is_empty(), "{label}: windowed facing must paint");
                let _ = viewer.retire_painted_tiles(&win_keys, cx);
                let win_zoom = win_frame.zoom;

                // Enter 4K fullscreen (3840x2160 @ 2x): must stay FitWidth, fill 4K, no refusal.
                let during_fs = viewer.prepare(fullscreen_4k, 2.0, false, cx);
                assert_eq!(
                    viewer.zoom,
                    Zoom::FitWidth,
                    "{label}: fullscreen resize must keep FitWidth"
                );
                assert_ne!(
                    viewer.editor.feedback_state().map(|n| n.key()),
                    Some("zoom.memoryLimited"),
                    "{label}: fullscreen resize must not refuse for memory"
                );
                assert!(
                    viewer.zoom_hold_before().is_some() && !during_fs.images.is_empty(),
                    "{label}: fullscreen resize holds old sharp view via zoom hold"
                );
                deliver_tiles(viewer, &mut generation);
                let fs_frame = viewer.prepare(fullscreen_4k, 2.0, false, cx);
                assert!(viewer.page_turn_hold.is_none(), "{label}: 4K must settle");
                assert!(
                    fs_frame.zoom > win_zoom + 0.4,
                    "{label}: 4K FitWidth ({}) must scale up above windowed ({win_zoom})",
                    fs_frame.zoom
                );
                let fs_keys = keys_of(&fs_frame);
                for _ in 0..3 {
                    viewer.retire_painted_tiles(&fs_keys, cx);
                }
                let fs_bytes: u64 = fs_keys.iter().map(|k| k.bytes() * 2).sum();
                if fs_bytes >= viewer.ledger.share() {
                    for old_key in &win_keys {
                        assert!(
                            tiles_of(viewer).image(old_key).is_none(),
                            "{label}: old windowed tile must retire once 4K fills share"
                        );
                    }
                } else {
                    assert!(
                        viewer.ledger.used() <= viewer.ledger.share(),
                        "{label}: retained windowed tiles must stay within share"
                    );
                }

                // Explicit FitHeight, FitWidth, and 100% (fits window width) inside 4K fullscreen
                // must all succeed without zoom.memoryLimited.
                for target in [Zoom::FitHeight, Zoom::FitWidth, Zoom::Manual(1.0)] {
                    viewer.zoom_to(target, viewer.centre());
                    let _ = viewer.prepare(fullscreen_4k, 2.0, false, cx);
                    assert_eq!(
                        viewer.zoom, target,
                        "{label}: {target:?} must not roll back"
                    );
                    assert_ne!(
                        viewer.editor.feedback_state().map(|n| n.key()),
                        Some("zoom.memoryLimited"),
                        "{label}: {target:?} must not show zoom.memoryLimited"
                    );
                    deliver_tiles(viewer, &mut generation);
                    let settled = viewer.prepare(fullscreen_4k, 2.0, false, cx);
                    assert!(
                        viewer.page_turn_hold.is_none(),
                        "{label}: {target:?} must settle"
                    );
                    let ks = keys_of(&settled);
                    for _ in 0..3 {
                        viewer.retire_painted_tiles(&ks, cx);
                    }
                }

                // A truly overflowing zoom (6400%) under constrained 4K memory still ends cleanly
                // with rollback + zoom.memoryLimited and no crash.
                viewer.zoom_to(Zoom::FitWidth, viewer.centre());
                let _ = viewer.prepare(fullscreen_4k, 2.0, false, cx);
                deliver_tiles(viewer, &mut generation);
                let fw = viewer.prepare(fullscreen_4k, 2.0, false, cx);
                let fw_keys: Vec<_> = fw.images.iter().filter_map(|(_, _, k)| k.clone()).collect();
                let _ = viewer.retire_painted_tiles(&fw_keys, cx);

                viewer.zoom_to(Zoom::Manual(64.0), viewer.centre());
                let _ = viewer.prepare(fullscreen_4k, 2.0, false, cx);
                assert_eq!(
                    viewer.zoom,
                    Zoom::FitWidth,
                    "{label}: impossible 6400% zoom rolls back cleanly"
                );
                assert_eq!(
                    viewer.editor.feedback_state().map(|n| n.key()),
                    Some("zoom.memoryLimited"),
                    "{label}: impossible 6400% zoom shows memory-limited notice"
                );
            });
        }
    }

    #[gpui::test]
    fn resize_hold_keeps_old_picture_past_page_turn_deadline(cx: &mut gpui::TestAppContext) {
        let windowed = Bounds::new(point(px(0.), px(0.)), size(px(1280.), px(800.)));
        let fullscreen_4k = Bounds::new(point(px(0.), px(0.)), size(px(1920.), px(1080.)));
        let (dir, view, cx) = tab::tests::editable_tab("resize-hold-past-deadline", cx);
        let mut generation = 1u64;
        let mut old_images = Vec::new();
        let mut old_zoom = 0.0f32;
        view.update(cx, |viewer, cx| {
            viewer.zoom = Zoom::FitWidth;
            let _ = viewer.prepare(windowed, 2.0, false, cx);
            deliver_tiles(viewer, &mut generation);
            let settled = viewer.prepare(windowed, 2.0, false, cx);
            assert!(viewer.page_turn_hold.is_none());
            old_images = settled
                .images
                .iter()
                .map(|(_, img, _)| Arc::as_ptr(img) as usize)
                .collect();
            old_zoom = settled.zoom;
            assert!(!old_images.is_empty());

            // Resize to 4K fullscreen without delivering the new tiles yet.
            let during = viewer.prepare(fullscreen_4k, 2.0, false, cx);
            assert!(
                viewer.zoom_hold_before().is_some(),
                "resize must enter a zoom hold (not a timed turn hold)"
            );
            let during_images: Vec<_> = during
                .images
                .iter()
                .map(|(_, img, _)| Arc::as_ptr(img) as usize)
                .collect();
            assert_eq!(
                during_images, old_images,
                "resize must paint the old picture"
            );
        });

        // Advance well past PAGE_TURN_HOLD_LIMIT: unlike a page turn, a resize hold must not
        // expire into empty page shells while slow tiles are still rendering.
        cx.executor().advance_clock(PAGE_TURN_HOLD_LIMIT * 3);
        cx.run_until_parked();

        view.update(cx, |viewer, cx| {
            assert!(
                viewer.zoom_hold_before().is_some(),
                "resize hold must survive past PAGE_TURN_HOLD_LIMIT"
            );
            let still_waiting = viewer.prepare(fullscreen_4k, 2.0, false, cx);
            let waiting_images: Vec<_> = still_waiting
                .images
                .iter()
                .map(|(_, img, _)| Arc::as_ptr(img) as usize)
                .collect();
            assert_eq!(
                waiting_images, old_images,
                "old picture must remain painted until replacement tiles arrive"
            );

            // Once replacement tiles finally arrive, the resize settles cleanly.
            deliver_tiles(viewer, &mut generation);
            let after = viewer.prepare(fullscreen_4k, 2.0, false, cx);
            assert!(viewer.page_turn_hold.is_none());
            assert!(after.zoom > old_zoom);
            assert!(!after.images.is_empty());
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn display_scale_change_at_large_manual_zoom_under_little_memory_ends_sensibly(
        cx: &mut gpui::TestAppContext,
    ) {
        let screen = Bounds::new(point(px(0.), px(0.)), size(px(1920.), px(1080.)));
        let a4 = sheet(595.0, 842.0);
        let floor_policy = crate::ledger::Policy {
            cpu_bytes: crate::ledger::FLOOR,
            gpu_bytes: crate::ledger::FLOOR,
            ..crate::ledger::Policy::CONSTRAINED
        };
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let mut generation = 1u64;
            {
                let doc = viewer.document.as_mut().unwrap();
                doc.tiles.close(&mut viewer.ledger);
                doc.pages = vec![a4; 10];
            }
            viewer.ledger = crate::ledger::Ledger::new(floor_policy);
            viewer.view_mode = crate::layout::ViewMode::Facing;
            viewer.continuous = true;
            viewer.zoom = Zoom::Manual(8.0);

            // Settle 800% manual zoom on a 1x display.
            let _ = viewer.prepare(screen, 1.0, false, cx);
            deliver_tiles(viewer, &mut generation);
            let at_1x = viewer.prepare(screen, 1.0, false, cx);
            assert!(viewer.page_turn_hold.is_none());
            assert!(!at_1x.images.is_empty());

            // Move the window to a 2x display under the same tight 48 MiB floor (1x + 2x tiles
            // exceed the 96 MiB pool, exercising CannotCoexist -> restore_zoom_hold).
            let _ = viewer.prepare(screen, 2.0, false, cx);
            for _ in 0..3 {
                deliver_tiles(viewer, &mut generation);
                let _ = viewer.prepare(screen, 2.0, false, cx);
            }
            let settled = viewer.prepare(screen, 2.0, false, cx);
            assert!(
                viewer.page_turn_hold.is_none(),
                "display scale change must not leave a stuck hold"
            );
            assert!(
                !settled.images.is_empty(),
                "display scale change must still show rendered tiles"
            );
        });
    }

    #[gpui::test]
    fn settled_fit_width_resize_reuses_earlier_width_tiles_while_cancelled_zoom_retires_them(
        cx: &mut gpui::TestAppContext,
    ) {
        let wide = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(1600.)));
        let narrow = Bounds::new(point(px(280.), px(0.)), size(px(920.), px(1600.)));
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let mut generation = 1u64;
            viewer.continuous = false;
            viewer.zoom = Zoom::FitWidth;

            // 1. Settle FitWidth at the wider viewport (sidebar closed).
            let _ = viewer.prepare(wide, 1.0, false, cx);
            deliver_tiles(viewer, &mut generation);
            let wide_frame = viewer.prepare(wide, 1.0, false, cx);
            let wide_keys = keys_of(&wide_frame);
            assert!(!wide_keys.is_empty());
            viewer.retire_painted_tiles(&wide_keys, cx);

            // 2. Resize to the narrower viewport (sidebar open) and settle through rest.
            let first = viewer.prepare(narrow, 1.0, false, cx);
            let hit = |v: &Viewer| v.document.as_ref().unwrap().text.placement(1).unwrap();
            let before = hit(viewer);
            assert!(first.waiting && first.zoom < wide_frame.zoom);
            assert_eq!(before.bounds, first.pages[0]);
            assert!(!first.images.is_empty());
            assert!(first.images.iter().all(|(_, image, _)| {
                wide_frame
                    .images
                    .iter()
                    .any(|(_, old, _)| Arc::ptr_eq(old, image))
            }));
            assert_eq!(viewer.prepare(narrow, 1.0, false, cx).pages, first.pages);
            deliver_tiles(viewer, &mut generation);
            let narrow_frame = viewer.prepare(narrow, 1.0, false, cx);
            assert!(viewer.page_turn_hold.is_none());
            assert_eq!(first.pages, narrow_frame.pages);
            assert_eq!(before.matrix, hit(viewer).matrix);
            let narrow_keys = keys_of(&narrow_frame);
            assert!(!narrow_keys.is_empty());
            viewer.retire_painted_tiles(&narrow_keys, cx);
            assert_eq!(
                viewer
                    .document
                    .as_mut()
                    .unwrap()
                    .tiles
                    .retire_other_scales(&mut viewer.ledger),
                0
            );
            for key in &wide_keys {
                assert!(
                    viewer.document.as_ref().unwrap().tiles.image(key).is_some(),
                    "earlier-width tile stays warm within the ordinary budget"
                );
            }

            // 3. Resize back to wide (sidebar closed): hits cache with zero new engine requests.
            let back = viewer.prepare(wide, 1.0, false, cx);
            assert!(
                viewer.page_turn_hold.is_none(),
                "cached earlier-width tiles settle without waiting on a zoom hold"
            );
            assert_eq!(
                viewer
                    .document
                    .as_mut()
                    .unwrap()
                    .tiles
                    .next_visible_request(999, &viewer.ledger),
                None,
                "toggling back to earlier width must reuse cached tiles without requesting"
            );
            assert_eq!(back.pages, wide_frame.pages);
            assert_eq!(hit(viewer).bounds, back.pages[0]);
            let back_keys = keys_of(&back);
            assert_eq!(back_keys, wide_keys);

            // 4. A cancelled zoom still retires its held tiles when dropped/rolled back.
            viewer.zoom_to(Zoom::Manual(3.0), viewer.centre());
            let _ = viewer.prepare(wide, 1.0, false, cx);
            assert!(viewer.zoom_hold_before().is_some());
            assert!(viewer.restore_zoom_hold(false, None));
            for _ in 0..3 {
                viewer.retire_painted_tiles(&wide_keys, cx);
            }
            assert!(viewer.page_turn_hold.is_none());
        });
    }
}
