//! A selected label's own pixels on clear ground, so that a drag moves the text and not an empty frame.
//! The engine draws them, like the page: the text then looks the same before, during and after the drag.

use super::*;
use crate::{
    djvu::answer,
    engine::{Error, Reply},
    pilot_edit::{Appearance, same_label},
    session::{Session, TileRequest},
};
use gpui::RenderImage;
use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Duration};

const READ_TIMEOUT: Duration = Duration::from_secs(60);
/// A label larger than this on screen is drawn smaller and enlarged.
const MAX_PIXELS: f64 = 8_000_000.;
const MAX_EDGE: f64 = 8192.;

/// What a picture shows: the label wherever it stands, and how the view turns and enlarges the page.
#[derive(Clone)]
struct Look {
    label: Entity,
    view: [f64; 4],
}

impl Look {
    fn of(label: &Entity, placed: &Placed) -> Self {
        let [a, b, c, d, ..] = placed.placement.matrix;
        Self {
            label: label.clone(),
            view: [a, b, c, d],
        }
    }

    /// How much larger `other` shows the same label, the same way round.
    fn enlarged(&self, other: &Self) -> Option<f64> {
        let length = |view: [f64; 4]| view[0].hypot(view[1]);
        let scale = length(other.view) / length(self.view);
        let turned = std::iter::zip(self.view, other.view)
            .any(|(a, b)| (a * scale - b).abs() > 1e-6 * length(other.view));
        (!turned && same_label(&self.label, &other.label)).then_some(scale)
    }

    fn same(&self, other: &Self) -> bool {
        self.enlarged(other)
            .is_some_and(|scale| (scale - 1.).abs() < 1e-6)
    }
}

struct Picture {
    look: Look,
    /// Logical window pixels at the look's own size, from the top left of the label's box.
    offset: Point<Pixels>,
    size: gpui::Size<Pixels>,
    pixels: Arc<RenderImage>,
}

#[derive(Default)]
struct Label {
    /// Kept while a sharper one is read.
    shown: Option<Picture>,
    /// Each look is asked for once, also one the engine cannot draw.
    asked: Option<Look>,
}

#[derive(Default)]
pub(in crate::viewport) struct LabelPictures {
    labels: HashMap<String, Label>,
    /// One engine process at a time.
    reading: bool,
    /// Bumped whenever the set of shown label pictures changes.
    version: u64,
}

/// The device pixels a label needs, and where they go.
struct Region {
    matrix: [f64; 6],
    pixels: [u32; 2],
    offset: Point<Pixels>,
    size: gpui::Size<Pixels>,
}

fn region(placed: &Placed, frame: Frame, scale_factor: f32) -> Region {
    let page = placed.placement.bounds.origin;
    let place = placement::enclosing(frame_corners(placed, frame));
    let sf = f64::from(scale_factor);
    // Whole device pixels of the page, as its tiles have them, and one more for soft edges.
    let edges = |start: Pixels, length: Pixels, page: Pixels| {
        let start = f64::from(f32::from(start - page)) * sf;
        let first = start.floor() - 1.;
        (
            first,
            (start + f64::from(f32::from(length)) * sf).ceil() + 1. - first,
        )
    };
    let (x, width) = edges(place.origin.x, place.size.width, page.x);
    let (y, height) = edges(place.origin.y, place.size.height, page.y);
    let shrink = (MAX_PIXELS / (width * height))
        .sqrt()
        .min(MAX_EDGE / width.max(height))
        .min(1.);
    let [a, b, c, d, e, f] = placed.placement.matrix;
    let from_page = |at: f64, page: Pixels| (at - f64::from(f32::from(page))) * sf;
    let logical = |device: f64| px((device / sf) as f32);
    Region {
        matrix: [
            a * sf,
            b * sf,
            c * sf,
            d * sf,
            from_page(e, page.x) - x,
            from_page(f, page.y) - y,
        ]
        .map(|value| value * shrink),
        pixels: [width, height].map(|edge| (edge * shrink).round().max(1.) as u32),
        offset: point(
            logical(x) - (place.origin.x - page.x),
            logical(y) - (place.origin.y - page.y),
        ),
        size: gpui::size(logical(width), logical(height)),
    }
}

/// One annotation of a page on clear ground, from an engine process of its own; blocks.
fn read_label(
    path: PathBuf,
    revision: String,
    appearance: Option<Arc<Appearance>>,
    tile: TileRequest,
) -> Result<RenderImage, Error> {
    let mut session = Session::open(path, revision)?;
    let pixels = label_pixels(&mut session, appearance.as_deref(), tile);
    let _ = session.close();
    pixels
}

fn label_pixels(
    session: &mut Session,
    appearance: Option<&Appearance>,
    tile: TileRequest,
) -> Result<RenderImage, Error> {
    let unexpected = || Error::new("protocol", "unexpected reply for a label picture");
    let Reply::Opened = answer(session, READ_TIMEOUT)? else {
        return Err(unexpected());
    };
    let previews: Vec<(&str, &str)> = appearance
        .iter()
        .map(|it| (it.digest.as_str(), it.document.as_str()))
        .collect();
    while !session.prepare_appearances(&previews)? {
        let Reply::Interned(_) = answer(session, READ_TIMEOUT)? else {
            return Err(unexpected());
        };
    }
    session.render(tile)?;
    let Reply::Tile(mut tile) = answer(session, READ_TIMEOUT)? else {
        return Err(unexpected());
    };
    crate::viewport::rgba_to_bgra(&mut tile.pixels);
    let pixels =
        image::RgbaImage::from_raw(tile.width, tile.height, tile.pixels).ok_or_else(unexpected)?;
    Ok(RenderImage::new([image::Frame::new(pixels)]))
}

impl LabelPictures {
    pub(super) fn version(&self) -> u64 {
        self.version
    }

    fn find(&self, label: &Entity, placed: &Placed) -> Option<(&Picture, f64)> {
        let shown = self.labels.get(&label.identity.id)?.shown.as_ref()?;
        Some((shown, shown.look.enlarged(&Look::of(label, placed))?))
    }

    fn placed(
        &self,
        doc: &Document,
        label: &Entity,
        held: Option<&[Placement]>,
        scale_factor: f32,
    ) -> Option<(Bounds<Pixels>, Bounds<Pixels>, Arc<RenderImage>)> {
        if label.kind != Kind::TextBox {
            return None;
        }
        let placed = Placed::on(doc, label, held)?;
        let (frame, (picture, scale)) =
            (Frame::of(label, placed.page)?, self.find(label, &placed)?);
        let place = placement::enclosing(frame_corners(&placed, frame));
        let scale = scale as f32;
        // On whole device pixels the text stays as sharp as on the page.
        let snap = |at: Pixels| px((f32::from(at) * scale_factor).round() / scale_factor);
        let origin = point(
            snap(place.origin.x + picture.offset.x * scale),
            snap(place.origin.y + picture.offset.y * scale),
        );
        let bounds = Bounds::new(origin, picture.size.map(|edge| edge * scale));
        Some((bounds, placed.placement.bounds, picture.pixels.clone()))
    }

    pub(super) fn bounds(
        &self,
        doc: &Document,
        label: &Entity,
        held: Option<&[Placement]>,
        scale_factor: f32,
    ) -> Option<Bounds<Pixels>> {
        self.placed(doc, label, held, scale_factor)
            .map(|(bounds, _, _)| bounds)
    }

    /// Paints `label` where it stands now; false without a picture of it.
    pub(super) fn paint(
        &self,
        window: &mut Window,
        doc: &Document,
        label: &Entity,
        held: Option<&[Placement]>,
    ) -> bool {
        let Some((bounds, clip, pixels)) = self.placed(doc, label, held, window.scale_factor())
        else {
            return false;
        };
        let clip = ContentMask { bounds: clip };
        window
            .with_content_mask(Some(clip), |window| {
                window.paint_image(bounds, bounds, gpui::Corners::default(), pixels, 0, false)
            })
            .is_ok()
    }

    /// Release every picture of the closing reader, even if the next file uses the same IDs.
    pub(in crate::viewport) fn retire(&mut self) -> impl Iterator<Item = Arc<RenderImage>> + '_ {
        self.version += 1;
        self.labels
            .drain()
            .filter_map(|(_, label)| label.shown.map(|picture| picture.pixels))
    }

    pub(in crate::viewport) fn clear(&mut self) {
        self.version += 1;
        self.labels.clear();
    }

    #[cfg(test)]
    pub(super) fn insert_for_test(&mut self, doc: &Document, label: &Entity) {
        let pixels = image::RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 255]));
        let placed = Placed::of(doc, label).expect("label placed");
        self.version += 1;
        self.labels.insert(
            label.identity.id.clone(),
            Label {
                shown: Some(Picture {
                    look: Look::of(label, &placed),
                    offset: Point::default(),
                    size: gpui::size(px(20.), px(20.)),
                    pixels: Arc::new(RenderImage::new([image::Frame::new(pixels)])),
                }),
                asked: None,
            },
        );
    }
}

impl Viewer {
    /// Reads the pictures of the selected labels, one after another, and drops those of labels that are
    /// neither selected nor painted by the view.
    pub(in crate::viewport) fn load_label_pictures(&mut self, cx: &mut Context<Self>) {
        let doc = self.document.as_ref();
        let edits = doc.and_then(|doc| doc.edits.as_ref());
        let selected = &self.editor.selected;
        let gone = self.label_pictures.labels.extract_if(|id, _| {
            let painted = || {
                doc.zip(edits.and_then(|edits| edits.get(id)))
                    .is_some_and(|(doc, label)| {
                        doc.painted_on(label.page_index)
                            .any(|entity| entity.identity.id == *id)
                    })
            };
            let visible = edits.and_then(|edits| edits.get(id)).is_some_and(|label| {
                doc.is_some_and(|doc| doc.text.placement(label.page_index as usize + 1).is_some())
            });
            !(visible && selected.contains(id) || painted())
        });
        let mut removed_shown = false;
        for (_, label) in gone {
            if let Some(shown) = label.shown {
                removed_shown = true;
                self.retired_stand_ins.push(shown.pixels);
            }
        }
        if removed_shown {
            self.label_pictures.version += 1;
        }
        let (Some(doc), Some(edits)) = (doc, edits) else {
            return;
        };
        if self.label_pictures.reading || doc.stale() || self.page_turn_hold.is_some() {
            return;
        }
        for label in selected.iter().filter_map(|id| edits.get(id)) {
            let id = &label.identity.id;
            let Some(placed) = Placed::of(doc, label).filter(|_| label.kind == Kind::TextBox)
            else {
                continue;
            };
            let look = Look::of(label, &placed);
            let known = self.label_pictures.labels.get(id);
            let shown = known.and_then(|it| it.shown.as_ref()).map(|it| &it.look);
            let asked = known.and_then(|it| it.asked.as_ref());
            if shown
                .into_iter()
                .chain(asked)
                .any(|known| known.same(&look))
            {
                continue;
            }
            // A label still being shaped has nothing to show; its shaping draws the view again.
            let (Some((slice, appearance)), Some(frame)) =
                (edits.label_slice(label), Frame::of(label, placed.page))
            else {
                continue;
            };
            let region = region(&placed, frame, self.scale_factor);
            let tile = TileRequest {
                generation: 0,
                page: label.page_index + 1,
                matrix: region.matrix,
                width: region.pixels[0],
                height: region.pixels[1],
                preview: false,
                view: None,
                opaque: false,
                slice,
            };
            let (reader, path, revision) = (doc.id, doc.path.clone(), doc.revision.to_string());
            let id = id.clone();
            self.label_pictures
                .labels
                .entry(id.clone())
                .or_default()
                .asked = Some(look.clone());
            self.label_pictures.reading = true;
            cx.spawn(async move |this, cx| {
                let read = cx
                    .background_executor()
                    .spawn(async move { read_label(path, revision, appearance, tile) })
                    .await;
                let picture = read.map(|pixels| Picture {
                    look,
                    offset: region.offset,
                    size: region.size,
                    pixels: Arc::new(pixels),
                });
                let _ = this.update(cx, |viewer, cx| viewer.label_read(reader, &id, picture, cx));
            })
            .detach();
            return;
        }
    }

    fn label_read(
        &mut self,
        reader: u64,
        id: &str,
        read: Result<Picture, Error>,
        cx: &mut Context<Self>,
    ) {
        self.label_pictures.reading = false;
        cx.notify();
        if self.document.as_ref().is_none_or(|doc| doc.id != reader) {
            return;
        }
        let picture = match read {
            Ok(picture) => picture,
            Err(error) => {
                log::warn!("label not drawn: [{}] {}", error.code, error.message);
                return;
            }
        };
        // Deselected meanwhile.
        let Some(label) = self.label_pictures.labels.get_mut(id) else {
            return;
        };
        let before = label.shown.replace(picture);
        self.label_pictures.version += 1;
        self.retired_stand_ins
            .extend(before.map(|before| before.pixels));
        self.hide_carried();
    }

    /// Takes the carried annotations off their page while the view paints them. A label stays until its
    /// picture is here: the drag never leaves less to see than there was.
    pub(super) fn hide_carried(&mut self) {
        let carried =
            self.editor.carry.as_ref().is_some_and(|carry| {
                carry.press.is_none() && carry.movable && carry.inline.is_none()
            });
        let Some(doc) = self.document.as_mut().filter(|_| carried) else {
            return;
        };
        if self.editor.image.is_some() {
            return;
        }
        let ready = |id: &&String| {
            let Some(label) = doc.edits.as_ref().and_then(|edits| edits.get(id)) else {
                return false;
            };
            label.kind != Kind::TextBox
                || Placed::of(doc, label)
                    .is_some_and(|placed| self.label_pictures.find(label, &placed).is_some())
        };
        let hidden: Vec<String> = self.editor.selected.iter().filter(ready).cloned().collect();
        if hidden != doc.hidden {
            doc.refresh_slices(Some(&hidden));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewport::tab::tests::editable_tab;
    use gpui::{Modifiers, MouseButton, VisualTestContext, size};

    const ID: &str = "caption";

    fn hidden(view: &gpui::Entity<Viewer>, cx: &VisualTestContext) -> Vec<String> {
        view.read_with(cx, |viewer, _| {
            viewer.document.as_ref().unwrap().hidden.clone()
        })
    }

    /// What the engine answers for the label as the view shows it now.
    fn picture(viewer: &Viewer) -> Picture {
        let doc = viewer.document.as_ref().unwrap();
        let label = doc.edits.as_ref().unwrap().get(ID).unwrap();
        let pixels = image::RgbaImage::new(4, 4);
        Picture {
            look: Look::of(label, &Placed::of(doc, label).unwrap()),
            offset: Point::default(),
            size: size(px(2.), px(2.)),
            pixels: Arc::new(RenderImage::new([image::Frame::new(pixels)])),
        }
    }

    #[gpui::test]
    fn a_dragged_label_stays_on_the_page_until_its_picture_moves(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("label-picture", cx);
        let start = cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let label = serde_json::from_value(json!({
                    "kind":"text-box","identity":{"id":ID,"pdfRef":"42 0 R"},
                    "pageIndex":0,"revision":1,"persistedRevision":1,"deleted":false,
                    "text":"Original","fontSize":14,"color":"#111827","rotation":0,
                    "rect":{"left":0.2,"top":0.15,"width":0.3,"height":0.06}
                }))
                .unwrap();
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                edits.import(vec![label], "rev-1").unwrap();
                viewer.commit_edits(edits, cx);
                viewer.editor.select(Some(ID.into()));
                cx.notify();
                let page = viewer.document.as_ref().unwrap().text.placement(1).unwrap();
                let page = page.bounds;
                page.origin + point(page.size.width * 0.3, page.size.height * 0.18)
            })
        });
        cx.run_until_parked();
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        let to = start + point(px(30.), px(40.));
        cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        assert_eq!(hidden(&view, cx), [""; 0], "the page still shows the label");

        // A previous reader can return the very same annotation ID and geometry.
        let reader = view.read_with(cx, |viewer, _| viewer.document.as_ref().unwrap().id);
        view.update(cx, |viewer, cx| {
            viewer.label_read(reader.wrapping_sub(1), ID, Ok(picture(viewer)), cx);
        });
        assert_eq!(
            hidden(&view, cx),
            [""; 0],
            "a stale answer hid the new label"
        );
        view.update(cx, |viewer, cx| {
            viewer.label_read(reader, ID, Ok(picture(viewer)), cx);
        });
        cx.run_until_parked();
        assert_eq!(
            hidden(&view, cx),
            [ID],
            "the view paints the picture instead"
        );

        // A picture of the label moves with it and grows with the page, but never shows older text.
        view.read_with(cx, |viewer, _| {
            let doc = viewer.document.as_ref().unwrap();
            let mut label = doc.edits.as_ref().unwrap().get(ID).unwrap().clone();
            let placed = Placed::of(doc, &label).unwrap();
            let scale = |label: &Entity| viewer.label_pictures.find(label, &placed).map(|it| it.1);
            label.fields["rect"]["left"] = 0.4.into();
            assert_eq!(scale(&label), Some(1.));
            label.fields["text"] = "Changed".into();
            assert_eq!(scale(&label), None);
        });
        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        assert_eq!(hidden(&view, cx), [""; 0]);

        view.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            assert!(edits.undo() && !edits.dirty());
            viewer.commit_edits(edits, cx);
            viewer.editor.select(None);
            cx.notify();
        });
        cx.run_until_parked();
        view.read_with(cx, |viewer, _| {
            assert!(
                viewer.label_pictures.labels.is_empty(),
                "kept a picture nothing needs"
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }
}
