//! An eraser stroke previews a set of touched shapes. Only the lift changes
//! the document, in the same single batch as deleting a selection.
use super::{Entity, Kind, Placed, Viewer, color, distance, lerp, marker_point, rect_field};
use crate::{
    shell::{commands::Action, settings::Settings, theme::Theme},
    viewport::editor::Tool,
};
use evb_pointer::{PointerSample, Source};
use gpui::{App, BorderStyle, Bounds, Context, MouseButton, Pixels, Point, point, px, size};

/// Stable's eraser radius in logical pixels, independent of page zoom.
const RADIUS: f32 = 8.;
type Position = Point<Pixels>;

pub(in crate::viewport) struct Eraser {
    page_index: u32,
    last: [f64; 2],
    pub(in crate::viewport) button: MouseButton,
    pub(super) ids: Vec<String>,
}

fn point_distance(p: Position, a: Position, b: Position) -> f32 {
    let dot = |u: Position, v: Position| {
        f32::from(u.x) * f32::from(v.x) + f32::from(u.y) * f32::from(v.y)
    };
    let ab = b - a;
    let length = dot(ab, ab);
    if length == 0. {
        return distance(a, p);
    }
    distance(p, lerp(a, b, (dot(p - a, ab) / length).clamp(0., 1.)))
}

/// A fast sweep can cross a stroke without either endpoint being near it.
fn touches([a, b]: [Position; 2], c: Position, d: Position, reach: f32) -> bool {
    let side = |u: Position, v: Position| {
        f32::from(u.x) * f32::from(v.y) - f32::from(u.y) * f32::from(v.x)
    };
    (side(b - a, c - a) * side(b - a, d - a) < 0. && side(d - c, a - c) * side(d - c, b - c) < 0.)
        || point_distance(a, c, d) <= reach
        || point_distance(b, c, d) <= reach
        || point_distance(c, a, b) <= reach
        || point_distance(d, a, b) <= reach
}

fn point_in_polygon(p: Position, vertices: &[Position]) -> bool {
    if vertices.len() < 3 {
        return false;
    }
    let (px, py) = (f32::from(p.x), f32::from(p.y));
    let mut inside = false;
    let mut j = vertices.len() - 1;
    for i in 0..vertices.len() {
        let (xi, yi) = (f32::from(vertices[i].x), f32::from(vertices[i].y));
        let (xj, yj) = (f32::from(vertices[j].x), f32::from(vertices[j].y));
        if ((yi > py) != (yj > py)) && (px < (xj - xi) * (py - yi) / (yj - yi) + xi) {
            inside = !inside;
        }
        j = i;
    }
    inside
}

impl Placed {
    fn touches_shape_stroke(
        &self,
        entity: &Entity,
        mut test: impl FnMut(Position, Position) -> bool,
    ) -> bool {
        let closed = super::shape_is_closed(entity);
        self.shape_paths(entity)
            .iter()
            .any(|path| match path.as_slice() {
                [] => false,
                [p] => test(*p, *p),
                [first, .., last] => {
                    path.windows(2).any(|edge| test(edge[0], edge[1]))
                        || (closed && test(*first, *last))
                }
            })
    }

    /// Whether the painted line of a shape, not only its frame, reaches into `area`.
    pub(super) fn line_enters(&self, entity: &Entity, area: Bounds<Pixels>) -> bool {
        let (a, b, c, d) = (
            area.origin,
            area.top_right(),
            area.bottom_right(),
            area.bottom_left(),
        );
        let reach = self.shape_width(entity) * 0.5;
        self.touches_shape_stroke(entity, |p, q| {
            area.contains(&p)
                || [[a, b], [b, c], [c, d], [d, a]]
                    .iter()
                    .any(|side| touches(*side, p, q, reach))
        })
    }

    /// Click and hover hit-test for shapes, reusing the eraser's stroke-distance check.
    /// Matches Stable (`pdf-viewer.css:405-411`, `--annotation-hit-width: max(14px, strokeWidth + 10px)`):
    /// - Filled rectangles, circles, and polygons match their interior as well as their stroke.
    /// - Selected rectangles and circles match their bounding box so dragging inside moves them.
    /// - Unselected unfilled rectangles/circles and all lines, arrows, and freehand strokes
    ///   match only their stroke within a small pixel tolerance, leaving the empty interior free
    ///   for text selection.
    pub(super) fn hits_shape(
        &self,
        entity: &Entity,
        position: Position,
        at: [f64; 2],
        selected: bool,
    ) -> bool {
        let tool = entity.fields["tool"].as_str().unwrap_or("rectangle");
        let figure = matches!(tool, "rectangle" | "circle");
        let has_fill = super::kinds::rgb(entity.fields.get("fill")).is_some();
        if figure
            && (selected || has_fill)
            && let Some(rect) = rect_field(entity, "rect")
            && (if tool == "rectangle" || selected {
                rect.contains(at)
            } else {
                let x = 2. * (at[0] - rect.left) / rect.width - 1.;
                let y = 2. * (at[1] - rect.top) / rect.height - 1.;
                x * x + y * y <= 1.
            })
        {
            return true;
        }
        if !figure
            && has_fill
            && entity
                .fields
                .get("pdfSubtype")
                .and_then(serde_json::Value::as_str)
                == Some("Polygon")
            && self
                .shape_paths(entity)
                .iter()
                .any(|path| point_in_polygon(position, path))
        {
            return true;
        }
        let reach = (self.shape_width(entity) * 0.5 + 5.).max(7.);
        self.touches_shape_stroke(entity, |a, b| point_distance(position, a, b) <= reach)
    }

    fn swept(&self, entity: &Entity, sweep: &[[f64; 2]]) -> bool {
        let tool = entity.fields["tool"].as_str().unwrap_or("rectangle");
        let figure = matches!(tool, "rectangle" | "circle");
        if figure
            && super::kinds::rgb(entity.fields.get("fill")).is_some()
            && let Some(rect) = rect_field(entity, "rect")
            && sweep.iter().any(|&p| {
                if tool == "rectangle" {
                    return rect.contains(p);
                }
                let x = 2. * (p[0] - rect.left) / rect.width - 1.;
                let y = 2. * (p[1] - rect.top) / rect.height - 1.;
                x * x + y * y <= 1.
            })
        {
            return true;
        }
        let reach = RADIUS + self.shape_width(entity) * 0.5;
        self.touches_shape_stroke(entity, |c, d| {
            sweep
                .windows(2)
                .any(|pair| touches([self.window(pair[0]), self.window(pair[1])], c, d, reach))
        })
    }
}

impl Viewer {
    pub(in crate::viewport) fn begin_eraser(
        &mut self,
        position: Position,
        button: MouseButton,
        sample: &PointerSample,
    ) {
        if self.editor.busy() || !self.can_annotate() || self.capture.active() {
            return;
        }
        let Some((page_index, last)) = self
            .document
            .as_ref()
            .and_then(|doc| doc.marker_at(position))
        else {
            return;
        };
        self.cancel_annotation();
        self.editor.pointer = sample.source;
        self.editor.eraser = Some(Eraser {
            page_index,
            last,
            button,
            ids: Vec::new(),
        });
        self.erase_to(position, sample);
    }

    pub(in crate::viewport) fn erase_to(&mut self, position: Position, sample: &PointerSample) {
        let Some(eraser) = &mut self.editor.eraser else {
            return;
        };
        self.editor.pen_hover = Some((position, sample.source));
        let Some(doc) = &mut self.document else {
            return;
        };
        let number = eraser.page_index as usize + 1;
        let (Some(edits), Some(placement)) = (&doc.edits, doc.text.placement(number)) else {
            return;
        };
        let placed = Placed {
            placement,
            page: doc.pages[number - 1],
        };
        // Store the last point on the page so a scroll or zoom between
        // samples does not move the start of the next segment.
        let mut sweep = vec![eraser.last];
        for [x, y] in sample.positions([position.x.into(), position.y.into()]) {
            if let Some(pdf) = doc.text.pdf_point_on(number, point(px(x), px(y))) {
                eraser.last = marker_point(placed.page, pdf);
                sweep.push(eraser.last);
            }
        }
        let count = eraser.ids.len();
        for entity in edits.on_page(eraser.page_index) {
            if entity.kind == Kind::Shape
                && !eraser.ids.contains(&entity.identity.id)
                && placed.swept(entity, &sweep)
            {
                eraser.ids.push(entity.identity.id.clone());
            }
        }
        if count != eraser.ids.len() {
            doc.refresh_slices(Some(&eraser.ids));
        }
    }

    pub(in crate::viewport) fn take_eraser(&mut self) -> Option<Eraser> {
        let eraser = self.editor.eraser.take()?;
        if !eraser.ids.is_empty()
            && let Some(doc) = &mut self.document
        {
            doc.refresh_slices(None);
        }
        Some(eraser)
    }

    pub(in crate::viewport) fn finish_eraser(&mut self, cx: &mut Context<Self>) {
        if let Some(eraser) = self.take_eraser()
            && !eraser.ids.is_empty()
        {
            self.delete_annotations(&eraser.ids, cx);
        }
        cx.notify();
    }

    #[expect(clippy::disallowed_methods, reason = "document: paint")]
    pub(in crate::viewport) fn pen_ring(&self, cx: &App) -> Option<[gpui::PaintQuad; 2]> {
        let (position, source) = self.editor.pen_hover?;
        let prefs = &cx.global::<Settings>().active;
        if !prefs.pen_tablet_mode {
            return None;
        }
        let doc = self.document.as_ref()?;
        let (number, _) = doc.text.pdf_point(position)?;
        let theme = Theme::new(prefs.dark);
        let (diameter, ink, style) = if source == Source::Eraser || self.editor.eraser.is_some() {
            (RADIUS * 2., theme.muted, BorderStyle::Dashed)
        } else if self.editor.tool == Some(Tool::Draw) {
            let placed = Placed {
                placement: doc.text.placement(number)?,
                page: doc.pages[number - 1],
            };
            let width = prefs.annotation_styles.ink_thickness as f32 * placed.scale();
            let (ink, _) = self.tool_style(Action::Draw, cx);
            (
                width.max(4.),
                color(Some(&serde_json::Value::String(ink.into())), 1.)?,
                BorderStyle::Solid,
            )
        } else {
            return None;
        };
        let r = px(diameter / 2.);
        let bounds = Bounds::new(position - point(r, r), size(px(diameter), px(diameter)));
        // Keep the ring visible over a shape of the same colour.
        Some([
            gpui::outline(bounds.dilate(px(1.)), theme.overlay, BorderStyle::Solid)
                .corner_radii(r + px(1.)),
            gpui::outline(bounds, ink, style).corner_radii(r),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{layout::PageBox, selection::layer::Placement};
    use serde_json::json;

    #[test]
    fn eraser_reaches_the_painted_edge_and_the_inside_of_a_filled_ellipse() {
        let view = [0., 0., 612., 792.];
        let placed = Placed {
            page: PageBox {
                view_box: view,
                rotation: 0,
                user_unit: 1.,
            },
            placement: Placement {
                number: 1,
                matrix: [2., 0., 0., -2., 0., 1584.],
                bounds: Bounds::default(),
                view,
            },
        };
        let mut shape: Entity = serde_json::from_value(json!({
            "kind":"shape", "identity":{"id":"stroke"}, "pageIndex":0,
            "revision":1,"persistedRevision":1,"deleted":false,"tool":"draw",
            "rect":{"left":0.1,"top":0.2,"width":0.8,"height":0.4},
            "strokeWidth":2,
            "strokes":[[{"x":0.1,"y":0.2},{"x":0.9,"y":0.2}],
                       [{"x":0.9,"y":0.6},{"x":0.1,"y":0.6}]]
        }))
        .unwrap();
        // At 2x, a 2-point stroke adds 2 pixels to the eraser's 8.
        let tap = |pixels: f64| [[0.5, 0.2 - pixels / 1584.]; 2];
        assert!(placed.swept(&shape, &tap(10.)));
        assert!(!placed.swept(&shape, &tap(11.)));
        assert!(!placed.swept(&shape, &[[0.9, 0.4]; 2]), "gap between paths");
        shape.fields.insert("tool".into(), json!("line"));
        shape.fields.insert(
            "points".into(),
            json!([{"x":0.1,"y":0.2},{"x":0.9,"y":0.6}]),
        );
        assert!(placed.swept(&shape, &[[0.9, 0.2], [0.1, 0.6]]));
        assert!(!placed.swept(&shape, &[[0.9, 0.2]; 2]));
        shape.fields.insert("tool".into(), json!("circle"));
        let centre = [[0.5, 0.4]; 2];
        assert!(!placed.swept(&shape, &centre));
        shape.fields.insert("fill".into(), json!("#ff0000"));
        assert!(placed.swept(&shape, &centre));
        assert!(!placed.swept(&shape, &[[0.12, 0.22]; 2]));
    }
}
