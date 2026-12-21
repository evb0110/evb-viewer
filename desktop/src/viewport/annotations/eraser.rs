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

impl Placed {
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
        let closed = figure
            || entity
                .fields
                .get("pdfSubtype")
                .and_then(serde_json::Value::as_str)
                == Some("Polygon");
        self.shape_paths(entity).iter().any(|path| {
            sweep.windows(2).any(|pair| {
                let leg = [self.window(pair[0]), self.window(pair[1])];
                match path.as_slice() {
                    [] => false,
                    [p] => touches(leg, *p, *p, reach),
                    [first, .., last] => {
                        path.windows(2)
                            .any(|edge| touches(leg, edge[0], edge[1], reach))
                            || (closed && touches(leg, *first, *last, reach))
                    }
                }
            })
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
        if self.editor.blocked() || !self.editable() || self.capture.active() {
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
        for entity in edits.live() {
            if entity.page_index == eraser.page_index
                && entity.kind == Kind::Shape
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
}

impl Viewer {
    pub(in crate::viewport) fn pen_ring(&self, cx: &App) -> Option<gpui::PaintQuad> {
        let (position, source) = self.editor.pen_hover?;
        let prefs = &cx.global::<Settings>().active;
        if !prefs.pen_tablet_mode {
            return None;
        }
        let doc = self.document.as_ref()?;
        let (number, _) = doc.text.pdf_point(position)?;
        let (diameter, ink, style) = if source == Source::Eraser || self.editor.eraser.is_some() {
            (
                RADIUS * 2.,
                Theme::new(prefs.dark).muted,
                BorderStyle::Dashed,
            )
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
        Some(gpui::outline(bounds, ink, style).corner_radii(r))
    }
}
