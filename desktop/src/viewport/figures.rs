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

#[derive(Default)]
pub(super) struct Rasters(HashMap<String, Orientations>);

impl Rasters {
    /// The decoded image of a pending raster; `None` while it cannot be decoded.
    pub(super) fn get(&mut self, image: &Value, rotation: u16) -> Option<Arc<RenderImage>> {
        let digest = image.get("sha256")?.as_str()?;
        let index = usize::from(rotation / 90);
        if let Some(found) = self.0.get(digest).and_then(|images| images[index].as_ref()) {
            return Some(found.clone());
        }
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(image.get("dataBase64")?.as_str()?)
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
        self.0.entry(digest.to_owned()).or_default()[index] = Some(decoded.clone());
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
    pub(super) fn place_image(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if self.editor.blocked() || !self.can_annotate() {
            return;
        }
        let Some(doc) = &mut self.document else {
            return;
        };
        let page_index = self.page.saturating_sub(1) as u32;
        let Some(page) = doc.pages.get(page_index as usize).copied() else {
            return;
        };
        match PilotEdit::image_draft(page_index, page, &bytes) {
            Ok(image) => {
                doc.text.clear();
                self.editor.tool = None;
                self.editor.select(None);
                self.editor.image = Some(image);
                self.record(json!({"event":"image-draft","page":page_index+1}));
            }
            Err(error) => self.editor.feedback(error.message),
        }
        cx.notify();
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

    /// The image command: a PNG or JPEG file from the system picker.
    pub(super) fn pick_image(&mut self, cx: &mut Context<Self>) {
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
                    Ok(bytes) => viewer.place_image(bytes, cx),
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
                    gpui::ImageFormat::Png | gpui::ImageFormat::Jpeg
                ) =>
            {
                Some(image.bytes.clone())
            }
            _ => None,
        });
        match image {
            Some(bytes) => {
                self.place_image(bytes, cx);
                true
            }
            None => false,
        }
    }
}
