//! Shapes and images (M17 piece C). A shape tool draws its figure by dragging on a page: a rectangle or an
//! ellipse in the dragged box, a line or an arrow from the press to the release. An image comes from a file
//! or the clipboard and is placed on the page in view, centred, at its natural size up to half the page;
//! its bytes stay with the annotation until Save writes them, so the source may go away.
use super::{PilotEdit, Viewer, editor::Tool};
use crate::{
    djvu::answer,
    engine::{Error, Reply},
    history::annotations::{Entity, Kind},
    jobs::files,
    pilot_edit::geometry::marker_point,
    session::{Session, TileRequest},
    shell::commands::Action,
};
use gpui::{Context, Pixels, Point, RenderImage};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

/// The figures the shape tools draw.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Figure {
    Rectangle,
    Circle,
    Line,
    Arrow,
}

impl Figure {
    pub(super) fn action(self) -> Action {
        match self {
            Self::Rectangle => Action::Rectangle,
            Self::Circle => Action::Circle,
            Self::Line => Action::Line,
            Self::Arrow => Action::Arrow,
        }
    }

    fn tool(self) -> &'static str {
        match self {
            Self::Rectangle => "rectangle",
            Self::Circle => "circle",
            Self::Line => "line",
            Self::Arrow => "arrow",
        }
    }
}

/// A figure being dragged out, in marker space of its page.
pub(super) struct Sketch {
    pub page_index: u32,
    pub figure: Figure,
    pub start: [f64; 2],
    pub end: [f64; 2],
}

impl Sketch {
    /// The shape's canonical fields: what `create` takes and what the view paints while dragging.
    pub(super) fn fields(
        &self,
        color: &str,
        width: f64,
        opacity: f64,
        fill: Option<&str>,
    ) -> Value {
        let [x0, y0] = self.start;
        let [x1, y1] = self.end;
        let rect = json!({"left": x0.min(x1), "top": y0.min(y1),
            "width": (x1 - x0).abs(), "height": (y1 - y0).abs()});
        let fill = fill.filter(|_| matches!(self.figure, Figure::Rectangle | Figure::Circle));
        let mut fields = json!({"tool": self.figure.tool(), "rect": rect, "strokeColor": color,
            "strokeWidth": width, "fill": fill, "opacity": opacity});
        if matches!(self.figure, Figure::Line | Figure::Arrow) {
            fields["points"] = json!([{"x": x0, "y": y0}, {"x": x1, "y": y1}]);
        }
        fields
    }

    pub(super) fn large_enough(&self) -> bool {
        let (w, h) = (
            (self.end[0] - self.start[0]).abs(),
            (self.end[1] - self.start[1]).abs(),
        );
        match self.figure {
            Figure::Line | Figure::Arrow => w.hypot(h) >= 0.005,
            _ => w >= 0.005 && h >= 0.005,
        }
    }
}

/// A raster can be placed at several orientations on the same page.
type Orientations = [Option<Arc<RenderImage>>; 4];

struct Preview {
    source: gpui::ImageId,
    rotation: f64,
    extent: [u32; 2],
    pixels: Arc<RenderImage>,
}

/// The pixels of the placed pictures a view paints itself. A new picture brings its own bytes; a saved
/// one is read from its document.
#[derive(Default)]
pub(super) struct Rasters {
    turns: HashMap<String, Orientations>,
    previews: HashMap<String, Preview>,
    /// Saved rasters the reader could draw only in part, across all their turns.
    partial: HashSet<String>,
    /// Saved pictures asked for, those that cannot be read too: each is read once.
    asked: HashSet<String>,
    /// Outstanding requests, including ones draining from a previous reader.
    pending: HashSet<(u64, String)>,
    /// Pixels nothing paints any more, still in the renderer.
    retired: Vec<Arc<RenderImage>>,
}

/// What tells two pictures apart. The digest of a saved one is that of its colours alone: a picture
/// with another mask can share it.
fn raster_key(image: &Value) -> Option<String> {
    let digest = image.get("sha256").and_then(Value::as_str);
    match saved_object(image) {
        Some((number, generation)) => Some(format!(
            "{number} {generation} {}",
            digest.unwrap_or_default()
        )),
        None => digest.map(str::to_owned),
    }
}

/// The object of a saved picture's pixels in its file.
fn saved_object(image: &Value) -> Option<(u64, u64)> {
    Some((
        image.get("objectNumber")?.as_u64()?,
        image.get("generationNumber")?.as_u64()?,
    ))
}

impl Rasters {
    /// GPUI stretches a sprite to an axis-aligned rectangle. For free turns
    /// rotate at the placed aspect ratio first, leaving the saved bytes alone.
    /// Keep only the latest preview per placement as the pointer moves.
    pub(super) fn get(
        &mut self,
        id: &str,
        image: &Value,
        data_base64: Option<&str>,
        rotation: f64,
        extent: [u32; 2],
    ) -> Option<Arc<RenderImage>> {
        let rotation = rotation.rem_euclid(360.);
        if rotation % 90. == 0. {
            let turned = self.previews.remove(id);
            self.retired.extend(turned.map(|preview| preview.pixels));
            return self.quarter_turn(image, data_base64, rotation as u16);
        }
        let source = self.quarter_turn(image, data_base64, 0)?;
        if let Some(preview) = self.previews.get(id)
            && preview.source == source.id
            && preview.rotation == rotation
            && preview.extent == extent
        {
            return Some(preview.pixels.clone());
        }
        let size = source.size(0);
        let input = image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(
            size.width.0 as u32,
            size.height.0 as u32,
            source.as_bytes(0)?,
        )?;
        let [w, h] = extent.map(|n| n.max(1) as f32);
        let (sin, cos) = (rotation as f32).to_radians().sin_cos();
        let width = w * cos.abs() + h * sin.abs();
        let height = h * cos.abs() + w * sin.abs();
        // A screen preview stays bounded even at the highest PDF zoom.
        let scale = (1024. / width.max(height)).min(1.);
        let (cols, rows) = (
            (width * scale).ceil() as u32,
            (height * scale).ceil() as u32,
        );
        let rotated = image::RgbaImage::from_fn(cols, rows, |i, j| {
            let x = ((i as f32 + 0.5) / cols as f32 - 0.5) * width;
            let y = ((j as f32 + 0.5) / rows as f32 - 0.5) * height;
            let u = (x * cos + y * sin) / w + 0.5;
            let v = (y * cos - x * sin) / h + 0.5;
            image::imageops::sample_bilinear(&input, u, v).unwrap_or(image::Rgba([0; 4]))
        });
        let pixels = Arc::new(RenderImage::new([image::Frame::new(rotated)]));
        let replaced = self.previews.insert(
            id.to_owned(),
            Preview {
                source: source.id,
                rotation,
                extent,
                pixels: pixels.clone(),
            },
        );
        self.retired.extend(replaced.map(|preview| preview.pixels));
        Some(pixels)
    }

    /// Whether the view can paint `picture`.
    pub(super) fn holds(&self, picture: &Entity) -> bool {
        picture.image_data_base64().is_some()
            || raster_key(&picture.fields["image"]).is_some_and(|key| self.turns.contains_key(&key))
    }

    /// Keeps only the pixels of `painted`, and returns the others for the renderer to drop.
    fn retain<'a>(
        &mut self,
        painted: impl Iterator<Item = &'a Entity>,
    ) -> std::vec::Drain<'_, Arc<RenderImage>> {
        let (mut ids, mut keys) = (HashSet::new(), HashSet::new());
        for picture in painted {
            ids.insert(picture.identity.id.as_str());
            keys.extend(picture.fields.get("image").and_then(raster_key));
        }
        let previews = self.previews.extract_if(|id, _| !ids.contains(id.as_str()));
        self.retired
            .extend(previews.map(|(_, preview)| preview.pixels));
        let turns = self.turns.extract_if(|key, _| !keys.contains(key));
        self.retired
            .extend(turns.flat_map(|(_, images)| images.into_iter().flatten()));
        self.asked.retain(|key| keys.contains(key));
        self.partial.retain(|key| keys.contains(key));
        self.retired.drain(..)
    }

    pub(super) fn into_images(self) -> impl Iterator<Item = Arc<RenderImage>> {
        self.previews
            .into_values()
            .map(|preview| preview.pixels)
            .chain(self.turns.into_values().flatten().flatten())
            .chain(self.retired)
    }

    /// Retain already drawn pixels across the document's own revision change,
    /// but requests for the previous reader do not belong to the new one.
    pub(super) fn reset_reads(&mut self) {
        self.asked.clear();
    }

    fn quarter_turn(
        &mut self,
        image: &Value,
        data_base64: Option<&str>,
        rotation: u16,
    ) -> Option<Arc<RenderImage>> {
        let key = raster_key(image)?;
        let index = usize::from(rotation / 90);
        if let Some(found) = self
            .turns
            .get(&key)
            .and_then(|images| images[index].as_ref())
        {
            return Some(found.clone());
        }
        let upright = self.turns.get(&key).and_then(|images| images[0].as_ref());
        let pixels = match upright {
            Some(upright) => {
                let size = upright.size(0);
                image::RgbaImage::from_raw(
                    size.width.0 as u32,
                    size.height.0 as u32,
                    upright.as_bytes(0)?.to_vec(),
                )?
            }
            None => {
                use base64::Engine as _;
                let encoded =
                    data_base64.or_else(|| image.get("dataBase64").and_then(Value::as_str))?;
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(encoded)
                    .ok()?;
                let mut pixels = draft_pixels(&bytes)?;
                super::rgba_to_bgra(&mut pixels);
                pixels
            }
        };
        let frame = image::Frame::new(match rotation {
            90 => image::imageops::rotate90(&pixels),
            180 => image::imageops::rotate180(&pixels),
            270 => image::imageops::rotate270(&pixels),
            _ => pixels,
        });
        let decoded = Arc::new(RenderImage::new([frame]));
        self.turns.entry(key).or_default()[index] = Some(decoded.clone());
        Some(decoded)
    }
}

/// How long the engine may take over one step of reading a saved picture.
const READ_TIMEOUT: Duration = Duration::from_secs(60);
/// A larger picture is read smaller: it is painted at most as large as the screen.
const MAX_READ_PIXELS: f64 = 8_000_000.;
/// All pictures painted at once share this many pixels (512 MB).
const MAX_PAINTED_PIXELS: f64 = 128_000_000.;
/// The longest edge every graphics card takes as one texture.
const MAX_READ_EDGE: f64 = 8192.;
/// Each read runs an engine process of its own.
const MAX_READS: usize = 3;
/// Pictures on pages out of sight are read only while no other read runs.
const MAX_READS_AHEAD: usize = 1;

/// The size at which a picture is read, within `pixels`.
fn read_size(width: f64, height: f64, pixels: f64) -> (f64, f64) {
    let scale = (pixels / (width * height))
        .sqrt()
        .min(MAX_READ_EDGE / width.max(height))
        .min(1.);
    let fit = |edge: f64| (edge * scale).round().max(1.);
    (fit(width), fit(height))
}

/// The pixels of a new picture, no more than are read of a saved one.
fn draft_pixels(bytes: &[u8]) -> Option<image::RgbaImage> {
    let reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format();
    let (w, h) = reader.ok()?.into_dimensions().ok()?;
    let (cols, rows) = read_size(w.into(), h.into(), MAX_READ_PIXELS);
    if cols >= f64::from(w) {
        return Some(image::load_from_memory(bytes).ok()?.into_rgba8());
    }
    small_jpeg(bytes, cols / f64::from(w)).or_else(|| {
        let image = image::load_from_memory(bytes).ok()?;
        Some(image.thumbnail_exact(cols as u32, rows as u32).into_rgba8())
    })
}

/// A JPEG decoded at an eighth of its size or more, up to `scale`, without its full pixels.
fn small_jpeg(bytes: &[u8], scale: f64) -> Option<image::RgbaImage> {
    use zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};
    use zune_jpeg::{JpegDecoder, JpegScale::*, zune_core};
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder.decode_headers().ok()?;
    let scales = [
        Eighth,
        Quarter,
        ThreeEighths,
        Half,
        FiveEighths,
        ThreeQuarters,
        SevenEighths,
    ];
    let scale = scales[((scale * 8.) as usize).clamp(1, 7) - 1];
    let (w, h) = decoder.scaled_dimensions(scale)?;
    let mut pixels = vec![0; decoder.scaled_output_buffer_size(scale)?];
    decoder.decode_scaled_into(scale, &mut pixels).ok()?;
    image::RgbaImage::from_raw(w as u32, h as u32, pixels)
}

/// The pixels of a saved picture, from its file in an engine process of its own; blocks.
pub(crate) fn read_saved(
    path: PathBuf,
    revision: String,
    page: u32,
    object: (u64, u64),
    pixels: f64,
) -> Result<(RenderImage, bool), Error> {
    let mut session = Session::open(path, revision)?;
    let pixels = saved_pixels(&mut session, page, object, pixels);
    let _ = session.close();
    pixels
}

fn saved_pixels(
    session: &mut Session,
    page: u32,
    (number, generation): (u64, u64),
    pixels: f64,
) -> Result<(RenderImage, bool), Error> {
    let unexpected = || Error::new("protocol", "unexpected reply for a saved picture");
    let object = json!({"num": number, "gen": generation});
    let Reply::Opened = answer(session, READ_TIMEOUT)? else {
        return Err(unexpected());
    };
    session.read_viewer_data(
        0,
        json!({"kind": "stampSize", "pageNumber": page, "ref": object}),
    )?;
    let Reply::Data {
        data: Some(size), ..
    } = answer(session, READ_TIMEOUT)?
    else {
        return Err(unexpected());
    };
    let edge = |key: &str| size[key].as_f64().filter(|edge| *edge >= 1.);
    let (Some(width), Some(height)) = (edge("width"), edge("height")) else {
        return Err(Error::new("image", "the engine cannot draw this picture"));
    };
    let (columns, rows) = read_size(width, height, pixels);
    session.render(TileRequest {
        generation: 0,
        page,
        matrix: [columns / width, 0., 0., -rows / height, 0., rows],
        width: columns as u32,
        height: rows as u32,
        exact_placement: false,
        exact_scans: false,
        preview: false,
        view: None,
        opaque: false,
        slice: json!({"intent": "none", "stamp": object}),
    })?;
    picture_pixels(answer(session, READ_TIMEOUT)?)
}

fn picture_pixels(reply: Reply) -> Result<(RenderImage, bool), Error> {
    let unexpected = || Error::new("protocol", "unexpected raster for a saved picture");
    let (mut tile, partial) = match reply {
        Reply::Tile(tile) => (tile, false),
        Reply::PartialTile(tile) => (tile, true),
        _ => return Err(unexpected()),
    };
    super::rgba_to_bgra(&mut tile.pixels);
    let pixels =
        image::RgbaImage::from_raw(tile.width, tile.height, tile.pixels).ok_or_else(unexpected)?;
    Ok((RenderImage::new([image::Frame::new(pixels)]), partial))
}

impl Viewer {
    // A moved picture is omitted from its page tile. Use the current placements,
    // since the same damaged raster can be on several pages or leave one on Undo.
    pub(super) fn damaged_picture_pages(&self) -> HashSet<u32> {
        let Some(doc) = &self.document else {
            return HashSet::new();
        };
        let pictures = doc.pictures.borrow();
        if pictures.partial.is_empty() {
            return HashSet::new();
        }
        let selected = self
            .editor
            .selected
            .iter()
            .filter_map(|id| doc.edits.as_ref()?.get(id));
        doc.painted_pictures()
            .chain(selected)
            .filter(|entity| {
                entity.kind == Kind::PlacedImage
                    && raster_key(&entity.fields["image"])
                        .is_some_and(|key| pictures.partial.contains(&key))
            })
            .map(|entity| entity.page_index + 1)
            .collect()
    }

    /// Reads the saved pictures the view is about to paint itself, those selected on the shown pages
    /// too: a drag then starts with the picture. Lets go of the pixels nothing paints any more.
    pub(super) fn load_pictures(&mut self, cx: &mut Context<Self>) {
        let Some(doc) = &self.document else {
            return;
        };
        let Some(edits) = &doc.edits else {
            return;
        };
        let painted = || {
            doc.painted_pictures()
                .chain(
                    self.editor
                        .selected
                        .iter()
                        .filter_map(|id| edits.get(id))
                        .filter(|entity| {
                            let page = entity.page_index as usize + 1;
                            entity.kind == Kind::PlacedImage && doc.text.placement(page).is_some()
                        }),
                )
                .chain(&self.editor.image)
        };
        let mut pictures = doc.pictures.borrow_mut();
        self.retired_stand_ins.extend(pictures.retain(painted()));
        if doc.stale() {
            return;
        }
        let shown = |picture: &Entity| {
            let page = picture.page_index as usize + 1;
            doc.text.placement(page).is_some()
        };
        let mut waiting: Vec<&Entity> = painted().collect();
        waiting.sort_by_key(|picture| !shown(picture));
        let pixels = (MAX_PAINTED_PIXELS / waiting.len().max(1) as f64).min(MAX_READ_PIXELS);
        for picture in waiting {
            let reads = if shown(picture) {
                MAX_READS
            } else {
                MAX_READS_AHEAD
            };
            if pictures.pending.len() >= reads {
                break;
            }
            let image = &picture.fields["image"];
            let (Some(key), Some(object)) = (raster_key(image), saved_object(image)) else {
                continue;
            };
            let (id, page) = (doc.id, picture.page_index + 1);
            if pictures.holds(picture)
                || pictures.pending.contains(&(id, key.clone()))
                || !pictures.asked.insert(key.clone())
            {
                continue;
            }
            pictures.pending.insert((id, key.clone()));
            let (path, revision) = (doc.path.clone(), doc.revision.to_string());
            cx.spawn(async move |this, cx| {
                let read = files::run(path.clone(), cx.background_executor(), move || {
                    read_saved(path, revision, page, object, pixels)
                })
                .await;
                let _ = this.update(cx, |viewer, cx| viewer.picture_read(id, key, read, cx));
            })
            .detach();
        }
    }

    fn picture_read(
        &mut self,
        id: u64,
        key: String,
        read: Result<(RenderImage, bool), Error>,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = &mut self.document else {
            return;
        };
        let pictures = doc.pictures.get_mut();
        if !pictures.pending.remove(&(id, key.clone())) {
            return;
        }
        if doc.id != id {
            // A carried cache still owns the old request's slot, but its
            // contents can no longer be used by the new reader.
            cx.notify();
            return;
        }
        match read {
            Ok((image, partial)) => {
                if partial {
                    pictures.partial.insert(key.clone());
                }
                pictures.turns.entry(key).or_default()[0] = Some(Arc::new(image));
                doc.update_slices();
            }
            Err(error) => log::warn!("saved picture not read: [{}] {}", error.code, error.message),
        }
        cx.notify();
    }
}

impl Viewer {
    /// The fields of the figure being dragged out, in the shape tools' current style.
    pub(super) fn sketch_fields(&self, sketch: &Sketch, cx: &gpui::App) -> Value {
        let (color, opacity) = self.tool_style(sketch.figure.action(), cx);
        let styles = &cx
            .global::<crate::shell::settings::Settings>()
            .active
            .annotation_styles;
        sketch.fields(
            color,
            styles.shape_stroke_width,
            opacity,
            styles.shape_fill_color.as_deref(),
        )
    }

    /// A press with a shape tool starts its figure on the page under it.
    pub(super) fn sketch_from(&mut self, position: Point<Pixels>) -> bool {
        let Some(Tool::Shape(figure)) = self.editor.tool else {
            return false;
        };
        let Some(doc) = self.document.as_ref().filter(|_| self.can_annotate()) else {
            return true;
        };
        if let Some((number, pdf)) = doc.text.pdf_point(position) {
            let at = marker_point(doc.pages[number - 1], pdf);
            self.editor.sketch = Some(Sketch {
                page_index: number as u32 - 1,
                figure,
                start: at,
                end: at,
            });
        }
        true
    }

    /// The pointer drags the figure's far corner, kept on its page.
    pub(super) fn sketch_to(&mut self, position: Point<Pixels>) -> bool {
        let Some(doc) = &self.document else {
            return false;
        };
        let Some(sketch) = self.editor.sketch.as_mut() else {
            return false;
        };
        let page = doc.pages[sketch.page_index as usize];
        if let Some(pdf) = doc
            .text
            .pdf_point_on(sketch.page_index as usize + 1, position)
        {
            let [x, y] = marker_point(page, pdf);
            sketch.end = [x.clamp(0., 1.), y.clamp(0., 1.)];
        }
        true
    }

    /// The release: the figure joins the history as one shape.
    pub(super) fn sketch_end(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(sketch) = self.editor.sketch.take() else {
            return matches!(self.editor.tool, Some(Tool::Shape(_)));
        };
        if !sketch.large_enough() {
            return true;
        }
        let Some(mut edits) = self.document.as_ref().and_then(|doc| doc.edits.clone()) else {
            return true;
        };
        edits.set_author(crate::shell::settings::Settings::author_name(cx));
        match edits.create(
            Kind::Shape,
            sketch.page_index,
            self.sketch_fields(&sketch, cx),
        ) {
            Ok(id) => {
                if !self.commit_edits(edits, cx) {
                    return true;
                }
                if self.keep_tool_active(Tool::Shape(sketch.figure), cx) {
                    self.editor.select(None);
                } else {
                    self.editor.tool = None;
                    self.editor.select(Some(id));
                }
                self.record(json!({"event":"shape-added","tool":sketch.figure.tool(),
                    "page":sketch.page_index + 1}));
            }
            Err(error) => self
                .editor
                .feedback_error("errors.annotation.create", &error),
        }
        cx.notify();
        true
    }

    /// Fix the target before opening a picker or admitting decoder work. A linked view
    /// cannot change the page correspondence while the request or its draft is live.
    fn begin_picture(
        &mut self,
        target: Option<(usize, [f64; 2])>,
        picking: bool,
        cx: &mut Context<Self>,
    ) -> Option<PictureRequest> {
        if self.editor.busy() || !self.can_annotate() || !self.finish_image(true, cx) {
            return None;
        }
        let doc = self.document.as_ref()?;
        let (page_index, at) = match target {
            Some((page, pt)) if page >= 1 && page <= doc.pages.len() => (page as u32 - 1, Some(pt)),
            _ => (self.page.saturating_sub(1) as u32, None),
        };
        let page = *doc.pages.get(page_index as usize)?;
        let shared = self.shared().cloned()?;
        let owner = shared.read(cx).key;
        let generation = self.shown_generation();
        let lease = match shared.update(cx, |doc, cx| doc.reserve_picture(generation, cx)) {
            Ok(lease) => lease,
            Err(error) => {
                self.editor
                    .feedback_error("errors.annotation.create", &error);
                cx.notify();
                return None;
            }
        };
        let request = PictureRequest {
            lease: Arc::downgrade(&lease),
            owner,
            page_index,
            page,
            at,
        };
        self.editor.picture_lease = Some(lease);
        self.editor.picture_left = false;
        self.editor.set_picture_picker(picking);
        self.sync_loading_delays(cx);
        cx.notify();
        Some(request)
    }

    /// A native choice begins decoder work only if this request still owns its lease.
    fn begin_picture_decode(&mut self, request: &PictureRequest, cx: &mut Context<Self>) -> bool {
        if !request.is_current(self) {
            return false;
        }
        self.editor.set_picture_picker(false);
        self.sync_loading_delays(cx);
        cx.notify();
        true
    }

    fn clear_picture(&mut self, cx: &mut Context<Self>) {
        if self.editor.picture_pending() && self.editor.picking() {
            self.editor.set_picture_picker(false);
        }
        let placed = self.editor.image.take().is_some();
        if placed && self.editor.tool.is_none() && std::mem::take(&mut self.editor.hand_before) {
            self.hand = true;
        }
        self.editor.picture_left = false;
        if let Some(lease) = self.editor.picture_lease.take() {
            if let Some(shared) = self.shared().cloned() {
                shared.update(cx, |doc, cx| doc.set_picture(&lease, None, cx));
            }
            self.sync_loading_delays(cx);
        }
        cx.notify();
    }

    /// The document's recovery record follows the picture being placed.
    pub(super) fn sync_picture(&self, cx: &mut Context<Self>) {
        if let (Some(shared), Some(lease), Some(image)) = (
            self.shared(),
            self.editor.picture_lease.as_ref(),
            self.editor.image.as_ref(),
        ) {
            let placed = Some(image.clone());
            shared.update(cx, |doc, cx| doc.set_picture(lease, placed, cx));
        }
    }

    fn complete_picture(
        &mut self,
        request: PictureRequest,
        result: Option<Result<crate::pilot_edit::PreparedImage, Error>>,
        cx: &mut Context<Self>,
    ) {
        // Cancel or a different document releases the old lease. A same-order Save or
        // OCR reopen keeps the lease: its new per-view reader ID is immaterial.
        if !request.is_current(self) {
            return;
        }
        if !self
            .shared()
            .is_some_and(|doc| doc.read(cx).key == request.owner)
        {
            self.clear_picture(cx);
            return;
        }
        let prepared = match result {
            Some(Ok(prepared)) => prepared,
            Some(Err(error)) => {
                self.clear_picture(cx);
                self.editor
                    .feedback_error("errors.annotation.create", &error);
                cx.notify();
                return;
            }
            None => {
                self.clear_picture(cx);
                return;
            }
        };
        let image = PilotEdit::image_draft_from_prepared(
            request.page_index,
            request.page,
            prepared,
            request.at,
        );
        if let Some(doc) = &mut self.document {
            doc.text.clear();
        }
        self.editor.select(None);
        self.editor.image = Some(image);
        self.end_tool();
        self.sync_picture(cx);
        self.sync_loading_delays(cx);
        self.record(json!({"event":"image-draft","page":request.page_index+1}));
        if self.editor.picture_left {
            self.finish_image(true, cx);
        }
        cx.notify();
    }

    #[cfg(test)]
    pub(super) fn place_image(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if let Some(request) = self.begin_picture(None, false, cx) {
            self.complete_picture(request, Some(crate::pilot_edit::prepare_image(&bytes)), cx);
        }
    }

    /// Ends placing a picture. Leaving the view or a command that needs the document applies it
    /// (`finish_note`); only Escape and Cancel throw it away. False when preparation or admission
    /// is not complete: the unfinished picture stays and the caller must not proceed.
    pub(crate) fn finish_image(&mut self, apply: bool, cx: &mut Context<Self>) -> bool {
        if !apply && (self.editor.image.is_some() || self.editor.picture_pending()) {
            self.editor.carry = None;
            self.clear_picture(cx);
            self.record(json!({"event":"image-cancelled"}));
            return true;
        }
        let Some(image) = self.editor.image.clone() else {
            return !self.editor.picture_pending();
        };
        self.editor.carry = None;
        cx.notify();
        if self.editor.busy() {
            return false;
        }
        let (Some(shared), Some(lease)) =
            (self.shared().cloned(), self.editor.picture_lease.as_ref())
        else {
            return false;
        };
        let author = crate::shell::settings::Settings::author_name(cx);
        let page = image.page_index + 1;
        let bytes = image.fields["image"]["byteLength"].as_u64();
        let edits = match shared.update(cx, |doc, cx| {
            doc.accept_picture(&self.tab.id, lease, image, author, cx)
        }) {
            Ok(edits) => edits,
            Err(error) => {
                self.editor
                    .feedback_error("errors.annotation.update", &error);
                return false;
            }
        };
        self.rested = false;
        if let Some(document) = &mut self.document {
            document.set_edits(edits);
        }
        self.clear_picture(cx);
        self.record(json!({"event":"image-added","page":page,"bytes":bytes}));
        true
    }

    /// The image command: a picture file from the system picker.
    pub(super) fn pick_image(&mut self, cx: &mut Context<Self>) {
        self.pick_image_at(None, cx);
    }

    /// Picks an image file and places it at the right-clicked page and point (or centred on the
    /// current page when `target` is `None`).
    pub(super) fn pick_image_at(
        &mut self,
        target: Option<(usize, [f64; 2])>,
        cx: &mut Context<Self>,
    ) {
        let Some(request) = self.begin_picture(target, true, cx) else {
            return;
        };
        let paths = crate::shell::picker::Files::Image.pick(cx);
        cx.spawn(async move |this, cx| {
            let result = match paths.await {
                Ok(Ok(Some(paths))) => match paths.into_iter().next() {
                    Some(path) => {
                        if !this
                            .update(cx, |viewer, cx| viewer.begin_picture_decode(&request, cx))
                            .unwrap_or(false)
                        {
                            return;
                        }
                        Some(
                            files::run(path.clone(), cx.background_executor(), move || {
                                crate::pilot_edit::read_image(&path)
                            })
                            .await,
                        )
                    }
                    None => None,
                },
                _ => None,
            };
            let _ = this.update(cx, |viewer, cx| {
                viewer.complete_picture(request, result, cx)
            });
        })
        .detach();
    }

    /// Paste with nothing to paste into: an image on the clipboard is placed on the page in view.
    pub(super) fn paste_image(&mut self, cx: &mut Context<Self>) -> bool {
        self.paste_image_at(None, cx)
    }

    /// Pastes an image from the clipboard at the right-clicked page and point
    /// (or centred on the current page when `target` is `None`). Preparing runs off the UI thread.
    pub(super) fn paste_image_at(
        &mut self,
        target: Option<(usize, [f64; 2])>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.editor.busy() || !self.can_annotate() {
            return false;
        }
        let wanted = evb_pointer::clipboard::Wanted::Picture;
        let image = wanted.read(|| cx.read_from_clipboard()).and_then(|item| {
            item.entries().iter().find_map(|entry| match entry {
                gpui::ClipboardEntry::Image(image) if PASTED.contains(&image.format) => {
                    Some(image.bytes.clone())
                }
                _ => None,
            })
        });
        let Some(bytes) = image else {
            cx.emit(super::TabEvent::CommandRefused(
                "annotations.noClipboardImage",
            ));
            return false;
        };
        let Some(request) = self.begin_picture(target, false, cx) else {
            return false;
        };
        cx.spawn(async move |this, cx| {
            let prepared = cx
                .background_executor()
                .spawn(async move { crate::pilot_edit::prepare_image(&bytes) })
                .await;
            let _ = this.update(cx, |viewer, cx| {
                viewer.complete_picture(request, Some(prepared), cx)
            });
        })
        .detach();
        true
    }
}

/// Runs that file's tests with ours, on every system: a dependency's own are not run.
#[cfg(test)]
#[path = "../../vendor/gpui_platform_windows/src/clipboard_data.rs"]
mod windows_clipboard_data;

/// The picture formats Paste Image accepts, best first.
const PASTED: [gpui::ImageFormat; 8] = [
    gpui::ImageFormat::Png,
    gpui::ImageFormat::Jpeg,
    gpui::ImageFormat::Webp,
    gpui::ImageFormat::Tiff,
    gpui::ImageFormat::Gif,
    gpui::ImageFormat::Bmp,
    gpui::ImageFormat::Svg,
    gpui::ImageFormat::Ico,
];

struct PictureRequest {
    lease: std::sync::Weak<()>,
    owner: u64,
    page_index: u32,
    page: crate::layout::PageBox,
    at: Option<[f64; 2]>,
}

impl PictureRequest {
    fn is_current(&self, viewer: &Viewer) -> bool {
        viewer
            .editor
            .picture_lease
            .as_ref()
            .is_some_and(|lease| std::sync::Weak::ptr_eq(&Arc::downgrade(lease), &self.lease))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewport::tab::tests::editable_tab;
    use crate::viewport::tab::tests::linked;
    use crate::workspace::close::{Confirmations, Decision, Scope};

    fn test_png() -> Vec<u8> {
        let mut bytes = Vec::new();
        image::RgbaImage::from_pixel(16, 8, image::Rgba([42, 90, 121, 255]))
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        bytes
    }

    #[test]
    fn a_large_new_picture_is_decoded_at_most_as_large_as_a_saved_one() {
        let large = image::RgbImage::from_pixel(4000, 3000, image::Rgb([42, 90, 121]));
        for format in [image::ImageFormat::Jpeg, image::ImageFormat::Png] {
            let mut bytes = std::io::Cursor::new(Vec::new());
            large.write_to(&mut bytes, format).unwrap();
            let shown = draft_pixels(bytes.get_ref()).unwrap();
            assert!(f64::from(shown.width() * shown.height()) <= MAX_READ_PIXELS);
            assert_eq!(shown.width() * 3, shown.height() * 4);
            let pixel = shown.get_pixel(shown.width() - 1, shown.height() - 1);
            let close = |(a, b): (&u8, u8)| a.abs_diff(b) <= 2;
            assert!(
                pixel.0.iter().zip([42, 90, 121, 255]).all(close),
                "{pixel:?}"
            );
        }
    }

    #[gpui::test]
    fn picture_picker_does_not_spend_decoder_reveal_grace(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("picture-picker-grace", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.status = crate::viewport::Status::Open;
                let before = viewer.visual_focus_state(window, cx);
                let request = viewer.begin_picture(None, true, cx).unwrap();
                assert!(viewer.editor.picking());
                assert!(viewer.focus_state(window, cx).busy);
                assert!(!viewer.unsaved(cx), "a pending file choice is not an edit");
                assert!(viewer.is_eviction_protected(cx));
                assert!(!viewer.accepts_input());
                viewer.force_busy_elapsed_for_test(Duration::from_secs(1));
                assert!(viewer.visual_focus_state(window, cx) == before);
                // The existing owner clears the elapsed clock while the picker is open.
                viewer.sync_loading_delays(cx);
                assert!(viewer.begin_picture_decode(&request, cx));
                assert!(!viewer.editor.picking());
                assert!(viewer.focus_state(window, cx).busy);
                assert!(viewer.visual_focus_state(window, cx) == before);
                viewer.force_busy_elapsed_for_test(Duration::from_secs(1));
                assert!(viewer.visual_focus_state(window, cx).busy);
                assert!(viewer.finish_image(false, cx));
                assert!(!viewer.editor.busy());
                assert!(viewer.visual_focus_state(window, cx) == before);
                assert!(
                    !viewer.begin_picture_decode(&request, cx),
                    "cancelled choice is stale"
                );
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn pending_picture_keeps_its_requested_page_after_leaving_and_blocks_linked_page_ops(
        cx: &mut gpui::TestAppContext,
    ) {
        let (views, cx) = linked(cx, "pending-picture-linked-page-op");
        let (a, b, shared, dir) = cx.read(|cx| {
            let views = views.read(cx);
            (
                views.a.clone(),
                views.b.clone(),
                views.shared.clone(),
                views.dir.clone(),
            )
        });
        let file = dir.join("picture.png");
        std::fs::write(&file, test_png()).unwrap();
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                viewer.set_view_for_test(2, crate::viewport::Zoom::FitWidth);
                viewer.pick_image(cx);
                // The actual native picker is still awaiting its answer.
                viewer.leave_toolbar_transients(window, cx);
                viewer.set_view_for_test(4, crate::viewport::Zoom::FitWidth);
            });
        });
        cx.run_until_parked();
        assert!(cx.did_prompt_for_paths());
        cx.update(|window, cx| {
            b.update(cx, |viewer, cx| {
                viewer.run_page_op(crate::pilot_edit::PageOp::Delete { pages: vec![0] }, viewer.shown_generation(), cx);
            });
            assert!(!shared.read(cx).paging(), "a linked deletion cannot be admitted while the picture target is outstanding");
            assert_eq!(b.read(cx).editor.feedback_state().map(|n|n.key()), Some("errors.annotation.finishPicture"));
            assert!(a.read(cx).snapshot(cx).is_none(), "transfer cannot discard the pending picture");
            assert_eq!(a.update(cx, |viewer, cx| viewer.may_close(Scope::Tab, true, &Confirmations::default(), window, cx)), Decision::Blocked);
            let refused = shared.update(cx, |doc,cx| doc.begin_save(crate::workspace::document::SaveIntent::Save, "unused", Arc::from([crate::viewport::tab::tests::PAGE;4]), cx));
            assert!(matches!(refused, Some(Err(error)) if error.code=="busy" && error.message=="Finish or cancel the picture being placed first."));
        });
        cx.simulate_path_prompt_response(move |_| Some(vec![file]));
        cx.run_until_parked();
        cx.read(|cx| {
            let edits = shared.read(cx).edits.as_ref().unwrap();
            let picture = edits
                .live()
                .next()
                .expect("leaving keeps the decoded picture");
            assert_eq!(picture.page_index, 1, "the request named original page 2");
            assert!(picture.image_data_base64().is_some());
            assert!(
                a.read(cx).editor.image.is_none(),
                "leaving applied it once ready"
            );
        });
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn linked_picture_drafts_block_page_ops_and_file_undo_but_cancel_and_apply_release_them(
        cx: &mut gpui::TestAppContext,
    ) {
        let (views, cx) = linked(cx, "picture-draft-linked-page-op");
        let (a, b, shared, dir) = cx.read(|cx| {
            let views = views.read(cx);
            (
                views.a.clone(),
                views.b.clone(),
                views.shared.clone(),
                views.dir.clone(),
            )
        });
        a.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            edits.ocr_adopted(crate::pilot_edit::Adopted { after: 2 });
            viewer.commit_edits(edits, cx);
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            a.update(cx, |viewer, cx| viewer.place_image(test_png(), cx));
            b.update(cx, |viewer, cx| {
                viewer.history(false, cx);
                assert_eq!(
                    viewer.editor.feedback_state().map(|n| n.key()),
                    Some("errors.annotation.finishPicture")
                );
                viewer.place_image(test_png(), cx);
            });
            a.update(cx, |viewer, cx| assert!(viewer.finish_image(false, cx)));
            // B's independent picture still reserves its target; A cannot move it.
            a.update(cx, |viewer, cx| {
                viewer.run_page_op(
                    crate::pilot_edit::PageOp::Delete { pages: vec![0] },
                    viewer.shown_generation(),
                    cx,
                );
            });
            assert!(!shared.read(cx).paging());
            assert_eq!(
                a.read(cx).editor.feedback_state().map(|n| n.key()),
                Some("errors.annotation.finishPicture")
            );
            let generation = shared.read(cx).generation;
            let revision = shared.read(cx).edits.as_ref().unwrap().bytes();
            b.update(cx, |viewer, cx| assert!(viewer.finish_image(true, cx)));
            assert_eq!(shared.read(cx).generation, generation);
            assert_eq!(shared.read(cx).edits.as_ref().unwrap().bytes(), revision);
            assert_eq!(shared.read(cx).edits.as_ref().unwrap().live().count(), 1);
        });
        cx.run_until_parked();
        // Now the ordinary page-op admission is free again. This fixture has no native store,
        // so only admission, not a successful native rewrite, is tested here.
        cx.update(|_, cx| {
            a.update(cx, |viewer, cx| {
                viewer.run_page_op(
                    crate::pilot_edit::PageOp::Delete { pages: vec![0] },
                    viewer.shown_generation(),
                    cx,
                );
            });
            assert!(shared.read(cx).paging());
        });
        cx.run_until_parked();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn refused_shared_picture_apply_keeps_the_bytes_and_blocks_a_linked_close(
        cx: &mut gpui::TestAppContext,
    ) {
        let (views, cx) = linked(cx, "picture-refused-apply");
        let (a, shared, dir) = cx.read(|cx| {
            let views = views.read(cx);
            (views.a.clone(), views.shared.clone(), views.dir.clone())
        });
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| viewer.place_image(test_png(), cx));
            let before = a.read(cx).editor.image.clone().unwrap();
            // Exercise the actual shared admission against an intentionally stale view projection.
            shared.update(cx, |doc, _| doc.edits.as_mut().unwrap().set_paging(true));
            assert_eq!(
                a.update(cx, |viewer, cx| viewer.may_close(
                    Scope::Tab,
                    true,
                    &Confirmations::default(),
                    window,
                    cx
                )),
                Decision::Blocked
            );
            assert_eq!(a.read(cx).editor.image.as_ref(), Some(&before));
            assert_eq!(shared.read(cx).edits.as_ref().unwrap().live().count(), 0);
            shared.update(cx, |doc, _| doc.edits.as_mut().unwrap().set_paging(false));
            assert!(a.update(cx, |viewer, cx| viewer.finish_image(true, cx)));
            assert_eq!(shared.read(cx).edits.as_ref().unwrap().live().count(), 1);
        });
        cx.run_until_parked();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn cancelling_pending_native_picture_ignores_late_selection_and_allows_next_insertion(
        cx: &mut gpui::TestAppContext,
    ) {
        let (views, cx) = linked(cx, "cancel-pending-picture");
        let (a, b, shared, dir) = cx.read(|cx| {
            let views = views.read(cx);
            (
                views.a.clone(),
                views.b.clone(),
                views.shared.clone(),
                views.dir.clone(),
            )
        });
        let path = dir.join("old.png");
        std::fs::write(&path, test_png()).unwrap();
        cx.update(|_, cx| a.update(cx, |viewer, cx| viewer.pick_image(cx)));
        cx.run_until_parked();
        assert!(cx.did_prompt_for_paths());
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                assert!(viewer.annotation_key("escape", false, window, cx))
            });
        });
        cx.simulate_path_prompt_response(move |_| Some(vec![path]));
        cx.run_until_parked();
        let invalid = dir.join("invalid.png");
        std::fs::write(&invalid, b"not an image").unwrap();
        cx.update(|_, cx| a.update(cx, |viewer, cx| viewer.pick_image(cx)));
        cx.run_until_parked();
        cx.simulate_path_prompt_response(move |_| Some(vec![invalid]));
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert!(
                a.read(cx).editor.image.is_none(),
                "a cancelled request cannot resurrect"
            );
            assert!(!a.read(cx).editor.busy());
            b.update(cx, |viewer, cx| {
                viewer.place_image(test_png(), cx);
                assert!(viewer.finish_image(true, cx));
            });
            assert_eq!(shared.read(cx).edits.as_ref().unwrap().live().count(), 1);
        });
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn cancelling_a_painted_picture_retires_its_editor_rasters(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("cancel-painted-picture", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                window.focus(&viewer.focus, cx);
                viewer.place_image(test_png(), cx);
            })
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(viewer.editor.image.is_some());
            let pictures = viewer.document.as_ref().unwrap().pictures.borrow();
            assert!(
                !pictures.turns.is_empty(),
                "the picture must really have been painted"
            );
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(viewer.editor.image.is_none());
            let pictures = viewer.document.as_ref().unwrap().pictures.borrow();
            assert!(pictures.turns.is_empty());
            assert!(pictures.previews.is_empty());
            assert!(pictures.asked.is_empty());
            let edits = viewer.document.as_ref().unwrap().edits.as_ref().unwrap();
            assert!(!edits.dirty());
            assert_eq!(edits.live().count(), 0);
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A saved picture that is moved stays on its page until the view can paint it, and never vanishes
    /// when its pixels cannot be read.
    #[gpui::test]
    fn a_saved_picture_leaves_the_page_only_once_the_view_paints_it(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("saved-picture", cx);
        let picture = json!({
            "kind": "placed-image", "identity": {"id": "picture", "pdfRef": "15 0 R"}, "pageIndex": 0,
            "revision": 1, "persistedRevision": 1, "deleted": false, "rotation": 0,
            "rect": {"left": 0.1, "top": 0.1, "width": 0.2, "height": 0.2},
            "image": {"objectNumber": 12, "generationNumber": 0, "byteLength": 8, "sha256": "ab"}
        });
        let picture: Entity = serde_json::from_value(picture).unwrap();
        view.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            edits.import(vec![picture.clone()], "rev-1").unwrap();
            assert!(edits.move_by("picture", 0.3, 0.).unwrap());
            viewer.commit_edits(edits, cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        view.update(cx, |viewer, cx| {
            let doc = viewer.document.as_mut().unwrap();
            assert_eq!(doc.painted_annotations().count(), 1);
            assert!(doc.changed_pages.is_empty(), "the page still shows it");

            let id = doc.id;
            let key = raster_key(&picture.fields["image"]).unwrap();
            doc.pictures.get_mut().pending.insert((id, key.clone()));
            let reply = Reply::PartialTile(crate::engine::Tile {
                generation: 0,
                width: 4,
                height: 2,
                reused: false,
                fonts: None,
                pixels: vec![200; 4 * 2 * 4],
            });
            viewer.picture_read(id, key, picture_pixels(reply), cx);
            let doc = viewer.document.as_ref().unwrap();
            assert_eq!(
                doc.changed_pages[&1].0["edits"]["entries"],
                json!([{"action": "delete", "id": "15R"}])
            );
            let mut pictures = doc.pictures.borrow_mut();
            let turned = pictures
                .get("picture", &picture.fields["image"], None, 90., [4, 2])
                .unwrap();
            assert_eq!((turned.size(0).width.0, turned.size(0).height.0), (2, 4));
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            cx.debug_bounds("page-notice").is_some(),
            "the overlay must report its missing rows"
        );
        // Nothing paints it after the Undo: the renderer gets both turns back.
        view.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            assert!(edits.undo());
            viewer.commit_edits(edits, cx);
            viewer.retired_stand_ins.clear();
            viewer.load_pictures(cx);
            assert_eq!(viewer.retired_stand_ins.len(), 2);
            let doc = viewer.document.as_ref().unwrap();
            assert!(doc.changed_pages.is_empty());
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("page-notice").is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_picture_in_sight_is_read_before_those_out_of_sight(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("pictures-in-sight", cx);
        // The one in sight comes last in the history.
        let picture = |n: u32| -> Entity {
            serde_json::from_value(json!({
                "kind": "placed-image",
                "identity": {"id": format!("p{n}"), "pdfRef": format!("{} 0 R", 100 + n)},
                "pageIndex": if n == 4 { 0 } else { 3 },
                "revision": 1, "persistedRevision": 1, "deleted": false, "rotation": 0,
                "rect": {"left": 0.1, "top": 0.1, "width": 0.2, "height": 0.2},
                "image": {"objectNumber": 200 + n, "generationNumber": 0, "byteLength": 8,
                    "sha256": "ab"}
            }))
            .unwrap()
        };
        cx.update(|window, cx| window.draw(cx).clear(cx));
        view.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            edits
                .import((0..5).map(picture).collect(), "rev-1")
                .unwrap();
            for n in 0..5 {
                assert!(edits.move_by(&format!("p{n}"), 0.3, 0.).unwrap());
            }
            viewer.commit_edits(edits, cx);
            let doc = viewer.document.as_ref().unwrap();
            assert!(doc.text.placement(1).is_some() && doc.text.placement(4).is_none());
            let id = doc.id;
            let pending = |viewer: &Viewer| {
                let pictures = viewer.document.as_ref().unwrap().pictures.borrow();
                let mut keys: Vec<_> = pictures
                    .pending
                    .iter()
                    .map(|(_, key)| key.clone())
                    .collect();
                keys.sort();
                keys
            };
            viewer.load_pictures(cx);
            assert_eq!(pending(viewer), ["204 0 ab"]);
            for next in ["200 0 ab", "201 0 ab"] {
                let read = pending(viewer).remove(0);
                let pixels = image::Frame::new(image::RgbaImage::new(4, 2));
                viewer.picture_read(id, read, Ok((RenderImage::new([pixels]), false)), cx);
                viewer.load_pictures(cx);
                viewer.load_pictures(cx);
                assert_eq!(pending(viewer), [next], "one at a time");
            }
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_late_picture_receipt_does_not_hide_the_current_original(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("late-picture", cx);
        let picture: Entity = serde_json::from_value(json!({
            "kind": "placed-image", "identity": {"id": "picture", "pdfRef": "15 0 R"}, "pageIndex": 0,
            "revision": 1, "persistedRevision": 1, "deleted": false, "rotation": 0,
            "rect": {"left": 0.1, "top": 0.1, "width": 0.2, "height": 0.2},
            "image": {"objectNumber": 12, "generationNumber": 0, "byteLength": 8, "sha256": "ab"}
        })).unwrap();
        view.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            edits.import(vec![picture.clone()], "rev-1").unwrap();
            assert!(edits.move_by("picture", 0.3, 0.).unwrap());
            viewer.commit_edits(edits, cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        view.update(cx, |viewer, cx| {
            let doc = viewer.document.as_mut().unwrap();
            assert!(doc.changed_pages.is_empty());
            let id = doc.id;
            let key = raster_key(&picture.fields["image"]).unwrap();
            let previous_id = id.wrapping_sub(1);
            let rasters = doc.pictures.get_mut();
            rasters.pending.insert((previous_id, key.clone()));
            rasters.asked.insert(key.clone());
            rasters.reset_reads();
            assert_eq!(rasters.pending.len(), 1, "the old read still counts");
            assert!(!rasters.asked.contains(&key));
            rasters.pending.insert((id, key.clone()));
            rasters.asked.insert(key.clone());
            let pixels = || RenderImage::new([image::Frame::new(image::RgbaImage::new(4, 2))]);
            viewer.picture_read(id.wrapping_sub(2), key.clone(), Ok((pixels(), false)), cx);
            assert_eq!(
                viewer
                    .document
                    .as_ref()
                    .unwrap()
                    .pictures
                    .borrow()
                    .pending
                    .len(),
                2
            );
            viewer.picture_read(previous_id, key.clone(), Ok((pixels(), true)), cx);
            let doc = viewer.document.as_ref().unwrap();
            assert!(
                doc.changed_pages.is_empty(),
                "unrelated receipt must not hide the current original"
            );
            assert_eq!(doc.pictures.borrow().pending.len(), 1);
            viewer.picture_read(id, key, Ok((pixels(), false)), cx);
            assert_eq!(
                viewer.document.as_ref().unwrap().changed_pages[&1].0["edits"]["entries"],
                json!([{"action": "delete", "id": "15R"}])
            );
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            cx.debug_bounds("page-notice").is_none(),
            "ignore damage from the previous reader"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Select All in a document full of pictures reads only those in sight, a few at a time.
    #[gpui::test]
    fn selecting_every_picture_reads_only_the_shown_ones(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("many-pictures", cx);
        let picture = |n: u32| -> Entity {
            serde_json::from_value(json!({
                "kind": "placed-image",
                "identity": {"id": format!("p{n}"), "pdfRef": format!("{} 0 R", 100 + n)},
                "pageIndex": if n < 10 { 0 } else { 5000 },
                "revision": 1, "persistedRevision": 1, "deleted": false, "rotation": 0,
                "rect": {"left": 0.1, "top": 0.1, "width": 0.2, "height": 0.2},
                "image": {"objectNumber": 200 + n, "generationNumber": 0, "byteLength": 8,
                    "sha256": "ab"}
            }))
            .unwrap()
        };
        view.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            edits
                .import((0..20).map(picture).collect(), "rev-1")
                .unwrap();
            viewer.commit_edits(edits, cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        view.update(cx, |viewer, cx| {
            viewer.editor.select(Some("p0".into()));
            assert!(viewer.select_all_annotations(cx));
            assert_eq!(viewer.editor.selected.len(), 20);
            let mut read = HashSet::new();
            loop {
                viewer.load_pictures(cx);
                let doc = viewer.document.as_ref().unwrap();
                let id = doc.id;
                let asked = doc.pictures.borrow().asked.clone();
                let next: Vec<_> = asked.difference(&read).cloned().collect();
                assert!(next.len() <= MAX_READS, "{next:?}");
                if next.is_empty() {
                    break;
                }
                for key in next {
                    let pixels = image::Frame::new(image::RgbaImage::new(4, 2));
                    viewer.picture_read(
                        id,
                        key.clone(),
                        Ok((RenderImage::new([pixels]), false)),
                        cx,
                    );
                    read.insert(key);
                }
            }
            assert_eq!(read.len(), 10, "only the pictures of the shown page");
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_picture_is_read_no_larger_than_a_texture_can_be() {
        assert_eq!(read_size(20_000., 300., MAX_READ_PIXELS), (8192., 123.));
        assert_eq!(read_size(400., 300., MAX_READ_PIXELS), (400., 300.));
        let (w, h) = read_size(3000., 2500., MAX_PAINTED_PIXELS / 100.);
        assert!(w * h <= 1.01 * MAX_PAINTED_PIXELS / 100.);
    }

    #[test]
    fn a_free_turn_rotates_the_preview_without_reusing_the_quarter_turn_slot() {
        let mut png = Vec::new();
        let pixels = image::RgbaImage::from_fn(80, 40, |x, _| {
            if x < 40 {
                image::Rgba([255, 0, 0, 255])
            } else {
                image::Rgba([0, 0, 255, 255])
            }
        });
        pixels
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let image = crate::pilot_edit::raster(&png).unwrap();
        let mut rasters = Rasters::default();
        let turned = rasters.get("one", &image, None, 120., [80, 40]).unwrap();
        let quarter = rasters.get("one", &image, None, 90., [80, 40]).unwrap();
        assert_eq!(quarter.size(0).width.0, 40);
        assert_eq!(quarter.size(0).height.0, 80);
        assert_eq!(turned.as_bytes(0).unwrap()[3], 0);
        let size = turned.size(0);
        let sample = |u: f32, v: f32| {
            let x = (size.width.0 as f32 * u) as usize;
            let y = (size.height.0 as f32 * v) as usize;
            let start = 4 * (y * size.width.0 as usize + x);
            &turned.as_bytes(0).unwrap()[start..start + 4]
        };
        // BGRA. A clockwise turn puts the right (blue) half at bottom left.
        assert_eq!(sample(0.35, 0.70), [255, 0, 0, 255]);
        assert_eq!(sample(0.65, 0.30), [0, 0, 255, 255]);
    }

    /// A clipboard carrying both text and a picture pastes the picture onto the page,
    /// whereas a copied file without an image entry is ignored.
    #[gpui::test]
    fn paste_image_places_picture_when_clipboard_also_has_text_and_ignores_files(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{ClipboardEntry, ClipboardItem, ClipboardString, ExternalPaths, Image};

        let (dir, view, cx) = editable_tab("paste-image-beside-text", cx);
        let file = ClipboardItem {
            entries: vec![
                ClipboardEntry::ExternalPaths(ExternalPaths(
                    [std::path::PathBuf::from("/figure.pdf")]
                        .into_iter()
                        .collect(),
                )),
                ClipboardEntry::String(ClipboardString::new("/figure.pdf".into())),
            ],
        };
        cx.write_to_clipboard(file);
        let pasted_file = cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.paste_image(cx)));
        assert!(!pasted_file, "copied files must not paste onto the page");

        let both = ClipboardItem {
            entries: vec![
                ClipboardEntry::String(ClipboardString::new(
                    "https://example.com/figure.png".into(),
                )),
                ClipboardEntry::Image(Image::from_bytes(gpui::ImageFormat::Png, test_png())),
            ],
        };
        cx.write_to_clipboard(both);
        let pasted_picture =
            cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.paste_image(cx)));
        assert!(
            pasted_picture,
            "picture beside text must start image placement on the page"
        );
        cx.run_until_parked();
        cx.read(|cx| {
            assert!(
                view.read(cx).editor.image.is_some(),
                "pasted picture beside text must create a placement draft"
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }
}
