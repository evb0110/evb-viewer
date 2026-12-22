//! Shapes and images (M17 piece C). A shape tool draws its figure by dragging on a page: a rectangle or an
//! ellipse in the dragged box, a line or an arrow from the press to the release. An image comes from a file
//! or the clipboard and is placed on the page in view, centred, at its natural size up to half the page;
//! its bytes stay with the annotation until Save writes them, so the source may go away.
use super::{PilotEdit, Viewer, editor::Tool};
use crate::{
    history::annotations::Kind, pilot_edit::geometry::marker_point, shell::commands::Action,
};
use gpui::{Context, Pixels, Point, RenderImage};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc};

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

    fn large_enough(&self) -> bool {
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

#[derive(Default)]
pub(super) struct Rasters {
    turns: HashMap<String, Orientations>,
    previews: HashMap<String, Preview>,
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
            self.previews.remove(id);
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
        self.previews.insert(
            id.to_owned(),
            Preview {
                source: source.id,
                rotation,
                extent,
                pixels: pixels.clone(),
            },
        );
        Some(pixels)
    }

    fn quarter_turn(
        &mut self,
        image: &Value,
        data_base64: Option<&str>,
        rotation: u16,
    ) -> Option<Arc<RenderImage>> {
        let digest = image.get("sha256")?.as_str()?;
        let index = usize::from(rotation / 90);
        if let Some(found) = self
            .turns
            .get(digest)
            .and_then(|images| images[index].as_ref())
        {
            return Some(found.clone());
        }
        use base64::Engine as _;
        let encoded = data_base64.or_else(|| image.get("dataBase64").and_then(Value::as_str))?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .ok()?;
        let mut pixels = image::load_from_memory(&bytes).ok()?.to_rgba8();
        // GPUI images are BGRA.
        for px in pixels.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
        let frame = image::Frame::new(match rotation {
            90 => image::imageops::rotate90(&pixels),
            180 => image::imageops::rotate180(&pixels),
            270 => image::imageops::rotate270(&pixels),
            _ => pixels,
        });
        let decoded = Arc::new(RenderImage::new([frame]));
        self.turns.entry(digest.to_owned()).or_default()[index] = Some(decoded.clone());
        Some(decoded)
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
        let Some(doc) = &self.document else {
            return false;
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
                self.commit_edits(edits, cx);
                if self.keep_tool_active(Tool::Shape(sketch.figure), cx) {
                    self.editor.select(None);
                } else {
                    self.editor.tool = None;
                    self.editor.annotation_select = true;
                    self.editor.select(Some(id));
                }
                self.record(json!({"event":"shape-added","tool":sketch.figure.tool(),
                    "page":sketch.page_index + 1}));
            }
            Err(error) => self.editor.feedback(error.message),
        }
        cx.notify();
        true
    }

    /// A paste or file choice opens a placement draft. The document
    /// and its linked views see only the final geometry, on Apply.
    pub(super) fn place_prepared_image(
        &mut self,
        prepared: crate::pilot_edit::PreparedImage,
        target: Option<(usize, [f64; 2])>,
        cx: &mut Context<Self>,
    ) {
        if self.editor.blocked() || !self.can_annotate() {
            return;
        }
        let Some(doc) = &mut self.document else {
            return;
        };
        let (page_index, at) = match target {
            Some((page, pt)) if page >= 1 && page <= doc.pages.len() => (page as u32 - 1, Some(pt)),
            _ => (self.page.saturating_sub(1) as u32, None),
        };
        let Some(page) = doc.pages.get(page_index as usize).copied() else {
            return;
        };
        let image = PilotEdit::image_draft_from_prepared(page_index, page, prepared, at);
        doc.text.clear();
        self.editor.tool = None;
        self.editor.annotation_select = false;
        self.editor.select(None);
        self.editor.image = Some(image);
        self.record(json!({"event":"image-draft","page":page_index+1}));
        cx.notify();
    }

    #[cfg(test)]
    pub(super) fn place_image(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        match crate::pilot_edit::prepare_image(&bytes) {
            Ok(prepared) => self.place_prepared_image(prepared, None, cx),
            Err(error) => {
                self.editor.feedback(error.message);
                cx.notify();
            }
        }
    }

    pub(super) fn finish_image(&mut self, apply: bool, cx: &mut Context<Self>) {
        let Some(image) = self.editor.image.take() else {
            return;
        };
        self.editor.carry = None;
        if apply && let Some((_, mut edits)) = self.edit_snapshot() {
            edits.set_author(crate::shell::settings::Settings::author_name(cx));
            let page = image.page_index + 1;
            let bytes = image.fields["image"]["byteLength"].as_u64();
            match edits.accept_image(image) {
                Ok(id) => {
                    self.commit_edits(edits, cx);
                    self.editor.select(Some(id));
                    self.record(json!({"event":"image-added","page":page,"bytes":bytes}));
                }
                Err(error) => self.editor.feedback(error.message),
            }
        } else {
            self.record(json!({"event":"image-cancelled"}));
        }
        cx.notify();
    }

    /// The image command: a PNG, JPEG, or WebP file from the system picker.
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
        if self.editor.blocked() || !self.can_annotate() {
            return;
        }
        let paths = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        let id = self.document.as_ref().map(|doc| doc.id);
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let read = cx
                .background_executor()
                .spawn(async move { crate::pilot_edit::read_image(&path) })
                .await;
            let _ = this.update(cx, |viewer, cx| {
                if viewer.document.as_ref().map(|doc| doc.id) != id {
                    return;
                }
                match read {
                    Ok(prepared) => viewer.place_prepared_image(prepared, target, cx),
                    Err(error) => {
                        viewer.editor.feedback(error.message);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// Paste with nothing to paste into: an image on the clipboard is placed on the page in view.
    pub(super) fn paste_image(&mut self, cx: &mut Context<Self>) -> bool {
        self.paste_image_at(None, cx)
    }

    /// Pastes a PNG, JPEG, or WebP image from the clipboard at the right-clicked page and point
    /// (or centred on the current page when `target` is `None`). Preparing runs off the UI thread.
    pub(super) fn paste_image_at(
        &mut self,
        target: Option<(usize, [f64; 2])>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.editor.blocked() || !self.can_annotate() {
            return false;
        }
        let Some(item) = cx.read_from_clipboard() else {
            return false;
        };
        let image = item.entries().iter().find_map(|entry| match entry {
            gpui::ClipboardEntry::Image(image)
                if matches!(
                    image.format,
                    gpui::ImageFormat::Png | gpui::ImageFormat::Jpeg | gpui::ImageFormat::Webp
                ) =>
            {
                Some(image.bytes.clone())
            }
            _ => None,
        });
        let Some(bytes) = image else {
            return false;
        };
        let id = self.document.as_ref().map(|doc| doc.id);
        cx.spawn(async move |this, cx| {
            let prepared = cx
                .background_executor()
                .spawn(async move { crate::pilot_edit::prepare_image(&bytes) })
                .await;
            let _ = this.update(cx, |viewer, cx| {
                if viewer.document.as_ref().map(|doc| doc.id) != id {
                    return;
                }
                match prepared {
                    Ok(prepared) => viewer.place_prepared_image(prepared, target, cx),
                    Err(error) => {
                        viewer.editor.feedback(error.message);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
