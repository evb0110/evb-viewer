//! Interpret opaque PDF vector paths in root user space. Never publish a
//! partial display list. The page reader checks resources and annotations
//! before compilation. The canvas applies its own viewport at replay time.

mod fonts;
mod page;
pub(crate) use page::compile_page;

use lopdf::{content::Operation, Object};
use serde::Serialize;
use std::rc::Rc;

/// Maximum input content-stream operations accepted for one page.
pub const MAX_OPERATIONS: usize = 16_384;
/// Maximum `q` / `Q` graphics-state stack nesting depth.
pub const MAX_GRAPHICS_STATE_DEPTH: usize = 256;
/// Maximum emitted [`DrawCommand`] entries for one page.
pub const MAX_DRAW_COMMANDS: usize = 8_000;
/// Maximum path construction verbs in a single active path.
pub const MAX_PATH_OPS_PER_PATH: usize = 8_192;
/// Maximum cumulative path construction verbs processed across one page.
pub const MAX_TOTAL_PATH_OPS: usize = 32_768;
/// Maximum elements in a `d` line-dash array.
pub const MAX_DASH_ARRAY_LEN: usize = 256;

/// Minimum absolute determinant accepted for an invertible 2D affine CTM.
const MIN_CTM_DETERMINANT: f64 = 1e-24;

/// Path verb: `ctx.moveTo(x, y)` (consumes 2 coordinates).
pub const PATH_OP_MOVE_TO: u8 = 0;
/// Path verb: `ctx.lineTo(x, y)` (consumes 2 coordinates).
pub const PATH_OP_LINE_TO: u8 = 1;
/// Path verb: `ctx.bezierCurveTo(x1, y1, x2, y2, x3, y3)` (consumes 6 coordinates).
pub const PATH_OP_CURVE_TO: u8 = 2;
/// Path verb: `ctx.rect(x, y, w, h)` (consumes 4 coordinates).
pub const PATH_OP_RECT: u8 = 3;
/// Path verb: `ctx.closePath()` (consumes 0 coordinates).
pub const PATH_OP_CLOSE: u8 = 4;
/// Unscaled TrueType quadratic curves, control point then endpoint.
pub const PATH_OP_QUAD_TO: u8 = 5;

/// Winding rule for path fills and clips, matching Canvas2D `CanvasFillRule`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FillRule {
    NonZero,
    EvenOdd,
}

/// Line cap style, matching Canvas2D `CanvasLineCap`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LineCap {
    Butt,
    Round,
    Square,
}

/// Line join style, matching Canvas2D `CanvasLineJoin`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LineJoin {
    Miter,
    Round,
    Bevel,
}

/// Separable PDF blend modes with exact Canvas2D `GlobalCompositeOperation` equivalents.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum BlendMode {
    #[serde(rename = "source-over")]
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
}

impl BlendMode {
    pub(crate) fn from_pdf_name(name: &[u8]) -> Result<Self, &'static str> {
        match name {
            b"Normal" | b"Compatible" => Ok(Self::Normal),
            b"Multiply" => Ok(Self::Multiply),
            b"Screen" => Ok(Self::Screen),
            b"Overlay" => Ok(Self::Overlay),
            b"Darken" => Ok(Self::Darken),
            b"Lighten" => Ok(Self::Lighten),
            b"ColorDodge" => Ok(Self::ColorDodge),
            b"ColorBurn" => Ok(Self::ColorBurn),
            b"HardLight" => Ok(Self::HardLight),
            b"SoftLight" => Ok(Self::SoftLight),
            b"Difference" => Ok(Self::Difference),
            b"Exclusion" => Ok(Self::Exclusion),
            _ => Err("unsupported blend mode"),
        }
    }
}

/// Standard PDF rendering intents (ISO 32000-1 Table 70).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RenderingIntent {
    AbsoluteColorimetric,
    RelativeColorimetric,
    Saturation,
    Perceptual,
}

impl RenderingIntent {
    pub(crate) fn from_pdf_name(name: &[u8]) -> Result<Self, &'static str> {
        match name {
            b"AbsoluteColorimetric" => Ok(Self::AbsoluteColorimetric),
            b"RelativeColorimetric" => Ok(Self::RelativeColorimetric),
            b"Saturation" => Ok(Self::Saturation),
            b"Perceptual" => Ok(Self::Perceptual),
            _ => Err("unsupported rendering intent"),
        }
    }
}

/// Validated graphics-state parameter updates extracted from an `/ExtGState` dictionary.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ExtGStateUpdate {
    pub(crate) line_width: Option<f64>,
    pub(crate) line_cap: Option<LineCap>,
    pub(crate) line_join: Option<LineJoin>,
    pub(crate) miter_limit: Option<f64>,
    pub(crate) dash: Option<(Vec<f64>, f64)>,
    pub(crate) rendering_intent: Option<RenderingIntent>,
    pub(crate) flatness: Option<f64>,
    pub(crate) stroke_alpha: Option<f64>,
    pub(crate) fill_alpha: Option<f64>,
    pub(crate) blend_mode: Option<BlendMode>,
}

/// Compact path geometry in root PDF user coordinates.
///
/// Each entry in `ops` is one of [`PATH_OP_MOVE_TO`]..=[`PATH_OP_QUAD_TO`] and
/// consumes a fixed number of `f64` values from `coords` in order.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct PathData {
    pub ops: Vec<u8>,
    pub coords: Vec<f64>,
}

/// A single Canvas2D display-list instruction in root PDF user coordinates.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum DrawCommand {
    Image {
        resource: String,
        width: u32,
        height: u32,
        matrix: [f64; 6],
        #[serde(skip_serializing_if = "is_false")]
        interpolate: bool,
        #[serde(skip_serializing_if = "is_false")]
        mask: bool,
    },
    /// The definition's zero-based index is shared by all uses on this page.
    DefineGlyph {
        path: PathData,
    },
    DrawGlyph {
        index: usize,
        matrix: [f64; 6],
    },
    /// Push Canvas2D state (`ctx.save()`), emitted lazily only to scope clips.
    Save,
    /// Pop Canvas2D state (`ctx.restore()`), paired 1:1 with `Save`.
    Restore,
    /// Set non-stroking (fill) sRGB color `[r, g, b]` in `0..=255`.
    SetFillColor {
        rgb: [u8; 3],
    },
    /// Set stroking sRGB color `[r, g, b]` in `0..=255`.
    SetStrokeColor {
        rgb: [u8; 3],
    },
    /// Set non-stroking (fill, glyph, image) alpha constant `ca` in `0.0..=1.0`.
    SetFillAlpha {
        alpha: f64,
    },
    /// Set stroking alpha constant `CA` in `0.0..=1.0`.
    SetStrokeAlpha {
        alpha: f64,
    },
    /// Set separable blend mode (`ctx.globalCompositeOperation`).
    SetBlendMode {
        mode: BlendMode,
    },
    /// Set stroke width in stroke-local PDF user units (`0.0` = 1-device-pixel hairline).
    SetLineWidth {
        width: f64,
    },
    /// Set stroke line cap style.
    SetLineCap {
        cap: LineCap,
    },
    /// Set stroke line join style.
    SetLineJoin {
        join: LineJoin,
    },
    /// Set stroke miter limit (strictly `> 0.0`).
    SetMiterLimit {
        limit: f64,
    },
    /// Set stroke dash pattern and phase.
    SetLineDash {
        array: Vec<f64>,
        phase: f64,
    },
    /// Construct `path` in root PDF user coordinates and execute in strict PDF order:
    /// 1. `fill` (if `Some`), 2. `stroke` (if `true`, using `stroke_matrix` if `Some`),
    /// 3. `clip` (if `Some`).
    Paint {
        path: PathData,
        #[serde(skip_serializing_if = "Option::is_none")]
        fill: Option<FillRule>,
        #[serde(skip_serializing_if = "is_false")]
        stroke: bool,
        #[serde(skip_serializing_if = "Option::is_none", rename = "strokeMatrix")]
        stroke_matrix: Option<[f64; 4]>,
        #[serde(skip_serializing_if = "Option::is_none")]
        clip: Option<FillRule>,
    },
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeviceColorSpace {
    Gray,
    Rgb,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Matrix2D {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    e: f64,
    f: f64,
}

impl Matrix2D {
    const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    fn from_operands(operands: &[Object]) -> Result<Self, &'static str> {
        let [a, b, c, d, e, f] = parse_f64_array::<6>(operands)?;
        let det = a * d - b * c;
        if !det.is_finite() || det.abs() < MIN_CTM_DETERMINANT {
            return Err("singular transformation matrix");
        }
        Ok(Self { a, b, c, d, e, f })
    }

    /// PDF 1.7 §8.3.3 concatenation: `CTM' = new * current` (row-vector convention).
    fn concat_onto(self, current: Self) -> Result<Self, &'static str> {
        let a = self.a * current.a + self.b * current.c;
        let b = self.a * current.b + self.b * current.d;
        let c = self.c * current.a + self.d * current.c;
        let d = self.c * current.b + self.d * current.d;
        let e = self.e * current.a + self.f * current.c + current.e;
        let f = self.e * current.b + self.f * current.d + current.f;
        if !(a.is_finite()
            && b.is_finite()
            && c.is_finite()
            && d.is_finite()
            && e.is_finite()
            && f.is_finite())
        {
            return Err("non-finite transformation matrix");
        }
        let det = a * d - b * c;
        if !det.is_finite() || det.abs() < MIN_CTM_DETERMINANT {
            return Err("singular transformation matrix");
        }
        Ok(Self {
            a: normalize_zero(a),
            b: normalize_zero(b),
            c: normalize_zero(c),
            d: normalize_zero(d),
            e: normalize_zero(e),
            f: normalize_zero(f),
        })
    }

    fn transform_point(self, x: f64, y: f64) -> Result<[f64; 2], &'static str> {
        let tx = self.a * x + self.c * y + self.e;
        let ty = self.b * x + self.d * y + self.f;
        if !tx.is_finite() || !ty.is_finite() {
            return Err("non-finite transformed coordinate");
        }
        Ok([normalize_zero(tx), normalize_zero(ty)])
    }

    fn is_axis_aligned(self) -> bool {
        self.b == 0.0 && self.c == 0.0
    }

    /// Returns the linear `[a, b, c, d]` stroke-pen transform when the CTM is not
    /// an exact axis-aligned unit isometry (identity, reflection, or 90-degree
    /// rotation). Translation `(e, f)` does not affect stroke geometry because
    /// path vertices are already in root PDF user coordinates.
    fn stroke_matrix(self) -> Option<[f64; 4]> {
        let is_exact_axis_isometry =
            (self.a.abs() == 1.0 && self.b == 0.0 && self.c == 0.0 && self.d.abs() == 1.0)
                || (self.a == 0.0 && self.b.abs() == 1.0 && self.c.abs() == 1.0 && self.d == 0.0);
        if is_exact_axis_isometry {
            None
        } else {
            Some([self.a, self.b, self.c, self.d])
        }
    }
}

#[derive(Clone, Debug)]
struct GraphicsState {
    text: page::TextState,
    ctm: Matrix2D,
    fill_color_space: DeviceColorSpace,
    stroke_color_space: DeviceColorSpace,
    fill_rgb: [u8; 3],
    stroke_rgb: [u8; 3],
    fill_alpha: f64,
    stroke_alpha: f64,
    blend_mode: BlendMode,
    line_width: f64,
    line_cap: LineCap,
    line_join: LineJoin,
    miter_limit: f64,
    dash_array: Rc<[f64]>,
    dash_phase: f64,
    flatness: f64,
    rendering_intent: RenderingIntent,
}

impl GraphicsState {
    fn new(empty_dash: &Rc<[f64]>) -> Self {
        Self {
            text: page::TextState::default(),
            ctm: Matrix2D::IDENTITY,
            fill_color_space: DeviceColorSpace::Gray,
            stroke_color_space: DeviceColorSpace::Gray,
            fill_rgb: [0, 0, 0],
            stroke_rgb: [0, 0, 0],
            fill_alpha: 1.0,
            stroke_alpha: 1.0,
            blend_mode: BlendMode::Normal,
            line_width: 1.0,
            line_cap: LineCap::Butt,
            line_join: LineJoin::Miter,
            miter_limit: 10.0,
            dash_array: Rc::clone(empty_dash),
            dash_phase: 0.0,
            flatness: 1.0,
            rendering_intent: RenderingIntent::RelativeColorimetric,
        }
    }
}

/// Tracks the exact style state currently held by the Canvas2D painter.
#[derive(Clone, Debug)]
struct EmittedState {
    fill_rgb: [u8; 3],
    stroke_rgb: [u8; 3],
    fill_alpha: f64,
    stroke_alpha: f64,
    blend_mode: BlendMode,
    line_width: f64,
    line_cap: LineCap,
    line_join: LineJoin,
    miter_limit: f64,
    dash_array: Rc<[f64]>,
    dash_phase: f64,
}

impl EmittedState {
    fn new(empty_dash: &Rc<[f64]>) -> Self {
        Self {
            fill_rgb: [0, 0, 0],
            stroke_rgb: [0, 0, 0],
            fill_alpha: 1.0,
            stroke_alpha: 1.0,
            blend_mode: BlendMode::Normal,
            line_width: 1.0,
            line_cap: LineCap::Butt,
            line_join: LineJoin::Miter,
            miter_limit: 10.0,
            dash_array: Rc::clone(empty_dash),
            dash_phase: 0.0,
        }
    }

    fn dash_matches(&self, pdf: &GraphicsState) -> bool {
        self.dash_phase.to_bits() == pdf.dash_phase.to_bits()
            && (Rc::ptr_eq(&self.dash_array, &pdf.dash_array)
                || (self.dash_array.len() == pdf.dash_array.len()
                    && self
                        .dash_array
                        .iter()
                        .zip(pdf.dash_array.iter())
                        .all(|(a, b)| a.to_bits() == b.to_bits())))
    }
}

struct SavedFrame {
    state: GraphicsState,
    emitted_save: bool,
}

#[derive(Default)]
struct PathBuilder {
    data: PathData,
    current_point: Option<[f64; 2]>,
    subpath_start: Option<[f64; 2]>,
    subpath_open: bool,
    last_was_move: bool,
    subpath_closed: bool,
    pending_clip: Option<FillRule>,
    total_path_ops: usize,
}

impl PathBuilder {
    fn charge_ops(&mut self, count: usize) -> Result<(), &'static str> {
        let next_path_len = self
            .data
            .ops
            .len()
            .checked_add(count)
            .ok_or("path operator limit exceeded")?;
        if next_path_len > MAX_PATH_OPS_PER_PATH {
            return Err("per-path operator limit exceeded");
        }
        let next_total = self
            .total_path_ops
            .checked_add(count)
            .ok_or("total path operator limit exceeded")?;
        if next_total > MAX_TOTAL_PATH_OPS {
            return Err("total path operator limit exceeded");
        }
        self.total_path_ops = next_total;
        Ok(())
    }

    fn require_no_pending_clip(&self) -> Result<(), &'static str> {
        if self.pending_clip.is_some() {
            return Err("path construction after clip operator before painting");
        }
        Ok(())
    }

    fn require_open_subpath(&self) -> Result<[f64; 2], &'static str> {
        if self.subpath_closed {
            return Err("path segment after closed subpath without moveto");
        }
        self.current_point
            .ok_or("path segment without current point")
    }

    fn pop_trailing_move(&mut self) {
        if self.last_was_move {
            self.data.ops.pop();
            let new_coord_len = self.data.coords.len().saturating_sub(2);
            self.data.coords.truncate(new_coord_len);
            self.last_was_move = false;
        }
    }

    fn move_to(&mut self, ctm: Matrix2D, x: f64, y: f64) -> Result<(), &'static str> {
        self.require_no_pending_clip()?;
        let p = ctm.transform_point(x, y)?;
        // PDF 1.7 Table 59: consecutive `m` overrides the previous lone `m`.
        // Charge `total_path_ops` monotonically so repeated `m` cannot bypass bounds.
        if self.last_was_move {
            let next_total = self
                .total_path_ops
                .checked_add(1)
                .ok_or("total path operator limit exceeded")?;
            if next_total > MAX_TOTAL_PATH_OPS {
                return Err("total path operator limit exceeded");
            }
            self.total_path_ops = next_total;
            let len = self.data.coords.len();
            self.data.coords[len - 2] = p[0];
            self.data.coords[len - 1] = p[1];
        } else {
            self.charge_ops(1)?;
            self.data.ops.push(PATH_OP_MOVE_TO);
            self.data.coords.extend_from_slice(&p);
        }
        self.current_point = Some(p);
        self.subpath_start = Some(p);
        self.subpath_open = true;
        self.last_was_move = true;
        self.subpath_closed = false;
        Ok(())
    }

    fn line_to(&mut self, ctm: Matrix2D, x: f64, y: f64) -> Result<(), &'static str> {
        self.require_no_pending_clip()?;
        let _ = self.require_open_subpath()?;
        let p = ctm.transform_point(x, y)?;
        self.charge_ops(1)?;
        self.data.ops.push(PATH_OP_LINE_TO);
        self.data.coords.extend_from_slice(&p);
        self.current_point = Some(p);
        self.last_was_move = false;
        Ok(())
    }

    fn curve_to(
        &mut self,
        ctm: Matrix2D,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        x3: f64,
        y3: f64,
    ) -> Result<(), &'static str> {
        self.require_no_pending_clip()?;
        let _ = self.require_open_subpath()?;
        let p1 = ctm.transform_point(x1, y1)?;
        let p2 = ctm.transform_point(x2, y2)?;
        let p3 = ctm.transform_point(x3, y3)?;
        self.charge_ops(1)?;
        self.data.ops.push(PATH_OP_CURVE_TO);
        self.data
            .coords
            .extend_from_slice(&[p1[0], p1[1], p2[0], p2[1], p3[0], p3[1]]);
        self.current_point = Some(p3);
        self.last_was_move = false;
        Ok(())
    }

    fn curve_to_v(
        &mut self,
        ctm: Matrix2D,
        x2: f64,
        y2: f64,
        x3: f64,
        y3: f64,
    ) -> Result<(), &'static str> {
        self.require_no_pending_clip()?;
        let p1 = self.require_open_subpath()?;
        let p2 = ctm.transform_point(x2, y2)?;
        let p3 = ctm.transform_point(x3, y3)?;
        self.charge_ops(1)?;
        self.data.ops.push(PATH_OP_CURVE_TO);
        self.data
            .coords
            .extend_from_slice(&[p1[0], p1[1], p2[0], p2[1], p3[0], p3[1]]);
        self.current_point = Some(p3);
        self.last_was_move = false;
        Ok(())
    }

    fn curve_to_y(
        &mut self,
        ctm: Matrix2D,
        x1: f64,
        y1: f64,
        x3: f64,
        y3: f64,
    ) -> Result<(), &'static str> {
        self.require_no_pending_clip()?;
        let _ = self.require_open_subpath()?;
        let p1 = ctm.transform_point(x1, y1)?;
        let p3 = ctm.transform_point(x3, y3)?;
        self.charge_ops(1)?;
        self.data.ops.push(PATH_OP_CURVE_TO);
        self.data
            .coords
            .extend_from_slice(&[p1[0], p1[1], p3[0], p3[1], p3[0], p3[1]]);
        self.current_point = Some(p3);
        self.last_was_move = false;
        Ok(())
    }

    fn close_subpath(&mut self, allow_with_pending_clip: bool) -> Result<(), &'static str> {
        if !allow_with_pending_clip {
            self.require_no_pending_clip()?;
        }
        if !self.subpath_open {
            // PDF 1.7 Table 59: closing an already-closed (or empty) subpath is a no-op.
            return Ok(());
        }
        self.charge_ops(1)?;
        self.data.ops.push(PATH_OP_CLOSE);
        self.current_point = self.subpath_start;
        self.subpath_open = false;
        self.last_was_move = false;
        self.subpath_closed = true;
        Ok(())
    }

    fn rect(&mut self, ctm: Matrix2D, x: f64, y: f64, w: f64, h: f64) -> Result<(), &'static str> {
        self.require_no_pending_clip()?;
        let x2 = x + w;
        let y2 = y + h;
        if !x2.is_finite() || !y2.is_finite() {
            return Err("non-finite rectangle coordinate");
        }
        let p0 = ctm.transform_point(x, y)?;
        let p1 = ctm.transform_point(x2, y)?;
        let p2 = ctm.transform_point(x2, y2)?;
        let p3 = ctm.transform_point(x, y2)?;

        if ctm.is_axis_aligned() {
            let rw = p1[0] - p0[0];
            let rh = p3[1] - p0[1];
            if !rw.is_finite() || !rh.is_finite() {
                return Err("non-finite transformed rectangle dimension");
            }
            // `re` starts with `x y m`, which overrides any preceding lone `m`.
            self.pop_trailing_move();
            self.charge_ops(1)?;
            self.data.ops.push(PATH_OP_RECT);
            self.data.coords.extend_from_slice(&[
                p0[0],
                p0[1],
                normalize_zero(rw),
                normalize_zero(rh),
            ]);
        } else {
            self.pop_trailing_move();
            self.charge_ops(5)?;
            self.data.ops.extend_from_slice(&[
                PATH_OP_MOVE_TO,
                PATH_OP_LINE_TO,
                PATH_OP_LINE_TO,
                PATH_OP_LINE_TO,
                PATH_OP_CLOSE,
            ]);
            self.data
                .coords
                .extend_from_slice(&[p0[0], p0[1], p1[0], p1[1], p2[0], p2[1], p3[0], p3[1]]);
        }

        self.current_point = Some(p0);
        self.subpath_start = Some(p0);
        self.subpath_open = false;
        self.last_was_move = false;
        self.subpath_closed = true;
        Ok(())
    }

    fn set_pending_clip(&mut self, rule: FillRule) -> Result<(), &'static str> {
        if self.pending_clip.is_some() {
            return Err("duplicate clip operator before painting");
        }
        self.pending_clip = Some(rule);
        Ok(())
    }

    fn take_path(&mut self) -> (PathData, Option<FillRule>) {
        let data = std::mem::take(&mut self.data);
        let clip = self.pending_clip.take();
        self.current_point = None;
        self.subpath_start = None;
        self.subpath_open = false;
        self.last_was_move = false;
        self.subpath_closed = false;
        (data, clip)
    }
}

struct Compiler {
    empty_dash: Rc<[f64]>,
    state: GraphicsState,
    stack: Vec<SavedFrame>,
    emitted: EmittedState,
    emitted_stack: Vec<EmittedState>,
    path: PathBuilder,
    commands: Vec<DrawCommand>,
}

impl Compiler {
    fn new() -> Self {
        let empty_dash: Rc<[f64]> = Rc::from([]);
        Self {
            state: GraphicsState::new(&empty_dash),
            emitted: EmittedState::new(&empty_dash),
            empty_dash,
            stack: Vec::new(),
            emitted_stack: Vec::new(),
            path: PathBuilder::default(),
            commands: Vec::new(),
        }
    }

    fn emit(&mut self, command: DrawCommand) -> Result<(), &'static str> {
        if self.commands.len() >= MAX_DRAW_COMMANDS {
            return Err("draw command limit exceeded");
        }
        self.commands.push(command);
        Ok(())
    }

    fn push_state(&mut self) -> Result<(), &'static str> {
        if self.path.pending_clip.is_some() {
            return Err("deferred clip cannot cross graphics state save/restore");
        }
        if self.stack.len() >= MAX_GRAPHICS_STATE_DEPTH {
            return Err("graphics state depth limit exceeded");
        }
        self.stack.push(SavedFrame {
            state: self.state.clone(),
            emitted_save: false,
        });
        Ok(())
    }

    fn pop_state(&mut self) -> Result<(), &'static str> {
        if self.path.pending_clip.is_some() {
            return Err("deferred clip cannot cross graphics state save/restore");
        }
        let Some(frame) = self.stack.pop() else {
            return Err("unmatched graphics state restore");
        };
        self.state = frame.state;
        if frame.emitted_save {
            self.emit(DrawCommand::Restore)?;
            let Some(saved_emitted) = self.emitted_stack.pop() else {
                return Err("internal emitted state stack underflow");
            };
            self.emitted = saved_emitted;
        }
        Ok(())
    }

    fn apply_ext_g_state(&mut self, update: ExtGStateUpdate) {
        if let Some(width) = update.line_width {
            self.state.line_width = width;
        }
        if let Some(cap) = update.line_cap {
            self.state.line_cap = cap;
        }
        if let Some(join) = update.line_join {
            self.state.line_join = join;
        }
        if let Some(limit) = update.miter_limit {
            self.state.miter_limit = limit;
        }
        if let Some((array, phase)) = update.dash {
            self.state.dash_array = if array.is_empty() {
                Rc::clone(&self.empty_dash)
            } else {
                Rc::from(array)
            };
            self.state.dash_phase = phase;
        }
        if let Some(intent) = update.rendering_intent {
            self.state.rendering_intent = intent;
        }
        if let Some(flatness) = update.flatness {
            self.state.flatness = flatness;
        }
        if let Some(alpha) = update.stroke_alpha {
            self.state.stroke_alpha = alpha;
        }
        if let Some(alpha) = update.fill_alpha {
            self.state.fill_alpha = alpha;
        }
        if let Some(mode) = update.blend_mode {
            self.state.blend_mode = mode;
        }
    }

    fn sync_blend_mode(&mut self) -> Result<(), &'static str> {
        if self.emitted.blend_mode != self.state.blend_mode {
            self.emit(DrawCommand::SetBlendMode {
                mode: self.state.blend_mode,
            })?;
            self.emitted.blend_mode = self.state.blend_mode;
        }
        Ok(())
    }

    fn sync_image_state(&mut self) -> Result<(), &'static str> {
        if self.emitted.fill_alpha.to_bits() != self.state.fill_alpha.to_bits() {
            self.emit(DrawCommand::SetFillAlpha {
                alpha: self.state.fill_alpha,
            })?;
            self.emitted.fill_alpha = self.state.fill_alpha;
        }
        self.sync_blend_mode()
    }

    fn sync_fill_state(&mut self) -> Result<(), &'static str> {
        if self.emitted.fill_rgb != self.state.fill_rgb {
            self.emit(DrawCommand::SetFillColor {
                rgb: self.state.fill_rgb,
            })?;
            self.emitted.fill_rgb = self.state.fill_rgb;
        }
        self.sync_image_state()
    }

    fn sync_stroke_state(&mut self) -> Result<(), &'static str> {
        if self.emitted.stroke_rgb != self.state.stroke_rgb {
            self.emit(DrawCommand::SetStrokeColor {
                rgb: self.state.stroke_rgb,
            })?;
            self.emitted.stroke_rgb = self.state.stroke_rgb;
        }
        if self.emitted.stroke_alpha.to_bits() != self.state.stroke_alpha.to_bits() {
            self.emit(DrawCommand::SetStrokeAlpha {
                alpha: self.state.stroke_alpha,
            })?;
            self.emitted.stroke_alpha = self.state.stroke_alpha;
        }
        self.sync_blend_mode()?;
        if self.emitted.line_width.to_bits() != self.state.line_width.to_bits() {
            self.emit(DrawCommand::SetLineWidth {
                width: self.state.line_width,
            })?;
            self.emitted.line_width = self.state.line_width;
        }
        if self.emitted.line_cap != self.state.line_cap {
            self.emit(DrawCommand::SetLineCap {
                cap: self.state.line_cap,
            })?;
            self.emitted.line_cap = self.state.line_cap;
        }
        if self.emitted.line_join != self.state.line_join {
            self.emit(DrawCommand::SetLineJoin {
                join: self.state.line_join,
            })?;
            self.emitted.line_join = self.state.line_join;
        }
        if self.emitted.miter_limit.to_bits() != self.state.miter_limit.to_bits() {
            self.emit(DrawCommand::SetMiterLimit {
                limit: self.state.miter_limit,
            })?;
            self.emitted.miter_limit = self.state.miter_limit;
        }
        if !self.emitted.dash_matches(&self.state) {
            self.emit(DrawCommand::SetLineDash {
                array: self.state.dash_array.to_vec(),
                phase: self.state.dash_phase,
            })?;
            self.emitted.dash_array = Rc::clone(&self.state.dash_array);
            self.emitted.dash_phase = self.state.dash_phase;
        }
        Ok(())
    }

    fn paint_path(
        &mut self,
        close_first: bool,
        fill: Option<FillRule>,
        stroke: bool,
    ) -> Result<(), &'static str> {
        if close_first {
            self.path.close_subpath(true)?;
        }
        let (path, clip) = self.path.take_path();

        // PDF.js and Poppler ignore W n and W* n without a constructed path.
        // A move-only or zero-area path still establishes an empty clip.
        if path.ops.is_empty() {
            return Ok(());
        }

        // A path containing only a lone `MoveTo` (not closed, no segments) paints nothing.
        let has_drawable_geometry = path.ops.iter().any(|&op| op != PATH_OP_MOVE_TO);
        let effective_fill = if has_drawable_geometry { fill } else { None };
        let effective_stroke = has_drawable_geometry && stroke;

        if effective_fill.is_none() && !effective_stroke && clip.is_none() {
            return Ok(());
        }

        // If this operation modifies the clipping path inside a `q` frame that has
        // not yet saved Canvas2D state, emit `Save` first so the matching `Q` can
        // restore the pre-clip state.
        if clip.is_some() {
            let needs_save = self.stack.last().is_some_and(|frame| !frame.emitted_save);
            if needs_save {
                self.emit(DrawCommand::Save)?;
                self.emitted_stack.push(self.emitted.clone());
                if let Some(frame) = self.stack.last_mut() {
                    frame.emitted_save = true;
                }
            }
        }

        if effective_fill.is_some() {
            self.sync_fill_state()?;
        }
        if effective_stroke {
            self.sync_stroke_state()?;
        }

        let stroke_matrix = if effective_stroke {
            self.state.ctm.stroke_matrix()
        } else {
            None
        };

        self.emit(DrawCommand::Paint {
            path,
            fill: effective_fill,
            stroke: effective_stroke,
            stroke_matrix,
            clip,
        })
    }

    fn execute(&mut self, operation: &Operation) -> Result<(), &'static str> {
        let operands = operation.operands.as_slice();
        match operation.operator.as_str() {
            // Graphics state stack & transforms
            "q" => {
                require_empty(operands)?;
                self.push_state()
            }
            "Q" => {
                require_empty(operands)?;
                self.pop_state()
            }
            "cm" => {
                let m = Matrix2D::from_operands(operands)?;
                self.state.ctm = m.concat_onto(self.state.ctm)?;
                Ok(())
            }

            // Line style & dash
            "w" => {
                let [width] = parse_f64_array::<1>(operands)?;
                if width < 0.0 {
                    return Err("negative line width");
                }
                self.state.line_width = width;
                Ok(())
            }
            "J" => {
                self.state.line_cap = parse_line_cap(operands)?;
                Ok(())
            }
            "j" => {
                self.state.line_join = parse_line_join(operands)?;
                Ok(())
            }
            "M" => {
                let [limit] = parse_f64_array::<1>(operands)?;
                if limit <= 0.0 {
                    return Err("non-positive miter limit");
                }
                self.state.miter_limit = limit;
                Ok(())
            }
            "d" => {
                let (array, phase) = parse_line_dash(operands, &self.empty_dash)?;
                self.state.dash_array = array;
                self.state.dash_phase = phase;
                Ok(())
            }
            "i" => {
                let [flatness] = parse_f64_array::<1>(operands)?;
                if !(0.0..=100.0).contains(&flatness) {
                    return Err("flatness tolerance out of range");
                }
                self.state.flatness = flatness;
                Ok(())
            }
            "ri" => {
                let [Object::Name(name)] = operands else {
                    return Err("invalid rendering intent operand");
                };
                self.state.rendering_intent = RenderingIntent::from_pdf_name(name)?;
                Ok(())
            }

            // DeviceGray / DeviceRGB colors
            "g" => {
                let [gray] = parse_f64_array::<1>(operands)?;
                let c = color_channel_to_u8(gray);
                self.state.fill_color_space = DeviceColorSpace::Gray;
                self.state.fill_rgb = [c, c, c];
                Ok(())
            }
            "G" => {
                let [gray] = parse_f64_array::<1>(operands)?;
                let c = color_channel_to_u8(gray);
                self.state.stroke_color_space = DeviceColorSpace::Gray;
                self.state.stroke_rgb = [c, c, c];
                Ok(())
            }
            "rg" => {
                let [r, g, b] = parse_f64_array::<3>(operands)?;
                self.state.fill_color_space = DeviceColorSpace::Rgb;
                self.state.fill_rgb = [
                    color_channel_to_u8(r),
                    color_channel_to_u8(g),
                    color_channel_to_u8(b),
                ];
                Ok(())
            }
            "RG" => {
                let [r, g, b] = parse_f64_array::<3>(operands)?;
                self.state.stroke_color_space = DeviceColorSpace::Rgb;
                self.state.stroke_rgb = [
                    color_channel_to_u8(r),
                    color_channel_to_u8(g),
                    color_channel_to_u8(b),
                ];
                Ok(())
            }
            "cs" => {
                let cs = parse_device_color_space(operands)?;
                self.state.fill_color_space = cs;
                self.state.fill_rgb = [0, 0, 0];
                Ok(())
            }
            "CS" => {
                let cs = parse_device_color_space(operands)?;
                self.state.stroke_color_space = cs;
                self.state.stroke_rgb = [0, 0, 0];
                Ok(())
            }
            "sc" | "scn" => {
                self.state.fill_rgb = parse_color_for_space(self.state.fill_color_space, operands)?;
                Ok(())
            }
            "SC" | "SCN" => {
                self.state.stroke_rgb =
                    parse_color_for_space(self.state.stroke_color_space, operands)?;
                Ok(())
            }

            // Path construction
            "m" => {
                let [x, y] = parse_f64_array::<2>(operands)?;
                self.path.move_to(self.state.ctm, x, y)
            }
            "l" => {
                let [x, y] = parse_f64_array::<2>(operands)?;
                self.path.line_to(self.state.ctm, x, y)
            }
            "c" => {
                let [x1, y1, x2, y2, x3, y3] = parse_f64_array::<6>(operands)?;
                self.path.curve_to(self.state.ctm, x1, y1, x2, y2, x3, y3)
            }
            "v" => {
                let [x2, y2, x3, y3] = parse_f64_array::<4>(operands)?;
                self.path.curve_to_v(self.state.ctm, x2, y2, x3, y3)
            }
            "y" => {
                let [x1, y1, x3, y3] = parse_f64_array::<4>(operands)?;
                self.path.curve_to_y(self.state.ctm, x1, y1, x3, y3)
            }
            "h" => {
                require_empty(operands)?;
                self.path.close_subpath(false)
            }
            "re" => {
                let [x, y, w, h] = parse_f64_array::<4>(operands)?;
                self.path.rect(self.state.ctm, x, y, w, h)
            }

            // Deferred clipping
            "W" => {
                require_empty(operands)?;
                self.path.set_pending_clip(FillRule::NonZero)
            }
            "W*" => {
                require_empty(operands)?;
                self.path.set_pending_clip(FillRule::EvenOdd)
            }

            // Path painting & end-path
            "S" => {
                require_empty(operands)?;
                self.paint_path(false, None, true)
            }
            "s" => {
                require_empty(operands)?;
                self.paint_path(true, None, true)
            }
            "f" | "F" => {
                require_empty(operands)?;
                self.paint_path(false, Some(FillRule::NonZero), false)
            }
            "f*" => {
                require_empty(operands)?;
                self.paint_path(false, Some(FillRule::EvenOdd), false)
            }
            "B" => {
                require_empty(operands)?;
                self.paint_path(false, Some(FillRule::NonZero), true)
            }
            "B*" => {
                require_empty(operands)?;
                self.paint_path(false, Some(FillRule::EvenOdd), true)
            }
            "b" => {
                require_empty(operands)?;
                self.paint_path(true, Some(FillRule::NonZero), true)
            }
            "b*" => {
                require_empty(operands)?;
                self.paint_path(true, Some(FillRule::EvenOdd), true)
            }
            "n" => {
                require_empty(operands)?;
                self.paint_path(false, None, false)
            }

            // Reject everything else (text, images/XObjects, shadings, ExtGState,
            // CMYK, marked content, compatibility blocks, unknown operators).
            _ => Err("unsupported PDF operator"),
        }
    }

    fn finish(self) -> Result<Vec<DrawCommand>, &'static str> {
        if !self.stack.is_empty() {
            return Err("unclosed graphics state save");
        }
        if self.path.pending_clip.is_some() {
            return Err("dangling clip operator at end of stream");
        }
        Ok(self.commands)
    }
}

#[cfg(test)]
/// Compiles a vector-path-only PDF content stream into a compact Canvas2D
/// display list in root PDF user coordinates.
pub fn compile_paths(operations: &[Operation]) -> Result<Vec<DrawCommand>, &'static str> {
    if operations.len() > MAX_OPERATIONS {
        return Err("operation count limit exceeded");
    }
    let mut compiler = Compiler::new();
    for operation in operations {
        compiler.execute(operation)?;
    }
    compiler.finish()
}

#[inline]
fn normalize_zero(value: f64) -> f64 {
    if value == 0.0 {
        0.0
    } else {
        value
    }
}

fn require_empty(operands: &[Object]) -> Result<(), &'static str> {
    if operands.is_empty() {
        Ok(())
    } else {
        Err("unexpected operands")
    }
}

fn parse_f64(object: &Object) -> Result<f64, &'static str> {
    let value = match *object {
        Object::Integer(v) => v as f64,
        Object::Real(v) => f64::from(v),
        _ => return Err("expected numeric operand"),
    };
    if !value.is_finite() {
        return Err("non-finite numeric operand");
    }
    Ok(normalize_zero(value))
}

fn parse_f64_array<const N: usize>(operands: &[Object]) -> Result<[f64; N], &'static str> {
    if operands.len() != N {
        return Err("wrong operand count");
    }
    let mut out = [0.0; N];
    for (dst, src) in out.iter_mut().zip(operands.iter()) {
        *dst = parse_f64(src)?;
    }
    Ok(out)
}

fn color_channel_to_u8(value: f64) -> u8 {
    let clamped = crate::pdf_source::written_real(value).clamp(0.0, 1.0);
    (clamped * 255.0).round_ties_even() as u8
}

fn parse_line_cap(operands: &[Object]) -> Result<LineCap, &'static str> {
    let [Object::Integer(code)] = operands else {
        return Err("invalid line cap operand");
    };
    match *code {
        0 => Ok(LineCap::Butt),
        1 => Ok(LineCap::Round),
        2 => Ok(LineCap::Square),
        _ => Err("unsupported line cap value"),
    }
}

fn parse_line_join(operands: &[Object]) -> Result<LineJoin, &'static str> {
    let [Object::Integer(code)] = operands else {
        return Err("invalid line join operand");
    };
    match *code {
        0 => Ok(LineJoin::Miter),
        1 => Ok(LineJoin::Round),
        2 => Ok(LineJoin::Bevel),
        _ => Err("unsupported line join value"),
    }
}

fn parse_line_dash(
    operands: &[Object],
    empty_dash: &Rc<[f64]>,
) -> Result<(Rc<[f64]>, f64), &'static str> {
    let [Object::Array(raw_array), phase_obj] = operands else {
        return Err("invalid line dash operands");
    };
    let phase = parse_f64(phase_obj)?;
    if raw_array.is_empty() {
        return Ok((Rc::clone(empty_dash), 0.0));
    }
    if raw_array.len() > MAX_DASH_ARRAY_LEN {
        return Err("line dash array length limit exceeded");
    }
    let mut array = Vec::with_capacity(raw_array.len());
    let mut any_positive = false;
    for item in raw_array {
        let len = parse_f64(item)?;
        if len < 0.0 {
            return Err("negative line dash length");
        }
        if len > 0.0 {
            any_positive = true;
        }
        array.push(len);
    }
    if !any_positive {
        return Err("all-zero line dash array");
    }
    Ok((Rc::from(array), phase))
}

fn parse_device_color_space(operands: &[Object]) -> Result<DeviceColorSpace, &'static str> {
    let [Object::Name(name)] = operands else {
        return Err("invalid color space operand");
    };
    match name.as_slice() {
        b"DeviceGray" => Ok(DeviceColorSpace::Gray),
        b"DeviceRGB" => Ok(DeviceColorSpace::Rgb),
        _ => Err("unsupported color space"),
    }
}

fn parse_color_for_space(
    space: DeviceColorSpace,
    operands: &[Object],
) -> Result<[u8; 3], &'static str> {
    match space {
        DeviceColorSpace::Gray => {
            let [gray] = parse_f64_array::<1>(operands)?;
            let c = color_channel_to_u8(gray);
            Ok([c, c, c])
        }
        DeviceColorSpace::Rgb => {
            let [r, g, b] = parse_f64_array::<3>(operands)?;
            Ok([
                color_channel_to_u8(r),
                color_channel_to_u8(g),
                color_channel_to_u8(b),
            ])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        compile_paths, DrawCommand, FillRule, LineCap, LineJoin, PathData, MAX_DASH_ARRAY_LEN,
        MAX_DRAW_COMMANDS, MAX_GRAPHICS_STATE_DEPTH, MAX_OPERATIONS, MAX_PATH_OPS_PER_PATH,
        MAX_TOTAL_PATH_OPS, PATH_OP_CLOSE, PATH_OP_CURVE_TO, PATH_OP_LINE_TO, PATH_OP_MOVE_TO,
        PATH_OP_RECT,
    };
    use lopdf::content::{Content, Operation};
    use lopdf::Object;

    fn parse_strict(stream: &str) -> Vec<Operation> {
        Content::decode_strict(stream.as_bytes())
            .expect("test stream should parse strictly")
            .operations
    }

    fn compile_str(stream: &str) -> Result<Vec<DrawCommand>, &'static str> {
        let ops = parse_strict(stream);
        compile_paths(&ops)
    }

    fn op(name: &str, operands: Vec<Object>) -> Operation {
        Operation::new(name, operands)
    }

    #[test]
    fn empty_stream_and_noop_end_path_produce_empty_display_list() {
        assert_eq!(compile_str(""), Ok(vec![]));
        assert_eq!(compile_str("0 0 10 20 re n"), Ok(vec![]));
        assert_eq!(compile_str("q 1 0 0 rg 5 w Q"), Ok(vec![]));
        assert_eq!(compile_str("0 0 m 10 10 m f"), Ok(vec![]));
        assert_eq!(compile_str("0 0 m S"), Ok(vec![]));
        assert_eq!(compile_str("h n"), Ok(vec![]));
    }

    #[test]
    fn rect_fill_and_all_paint_combinations_preserve_winding_and_close() {
        // f and F -> nonzero fill
        for operator in ["f", "F"] {
            let cmds = compile_str(&format!("10 20 100 50 re {operator}")).unwrap();
            assert_eq!(
                cmds,
                vec![DrawCommand::Paint {
                    path: PathData {
                        ops: vec![PATH_OP_RECT],
                        coords: vec![10.0, 20.0, 100.0, 50.0],
                    },
                    fill: Some(FillRule::NonZero),
                    stroke: false,
                    stroke_matrix: None,
                    clip: None,
                }]
            );
        }

        // f* -> evenodd fill
        let cmds = compile_str("10 20 100 50 re f*").unwrap();
        assert_eq!(
            cmds,
            vec![DrawCommand::Paint {
                path: PathData {
                    ops: vec![PATH_OP_RECT],
                    coords: vec![10.0, 20.0, 100.0, 50.0],
                },
                fill: Some(FillRule::EvenOdd),
                stroke: false,
                stroke_matrix: None,
                clip: None,
            }]
        );

        // S vs s on an open triangle
        let open_s = compile_str("0 0 m 10 0 l 10 10 l S").unwrap();
        assert_eq!(
            open_s,
            vec![DrawCommand::Paint {
                path: PathData {
                    ops: vec![PATH_OP_MOVE_TO, PATH_OP_LINE_TO, PATH_OP_LINE_TO],
                    coords: vec![0.0, 0.0, 10.0, 0.0, 10.0, 10.0],
                },
                fill: None,
                stroke: true,
                stroke_matrix: None,
                clip: None,
            }]
        );

        let closed_s = compile_str("0 0 m 10 0 l 10 10 l s").unwrap();
        assert_eq!(
            closed_s,
            vec![DrawCommand::Paint {
                path: PathData {
                    ops: vec![
                        PATH_OP_MOVE_TO,
                        PATH_OP_LINE_TO,
                        PATH_OP_LINE_TO,
                        PATH_OP_CLOSE
                    ],
                    coords: vec![0.0, 0.0, 10.0, 0.0, 10.0, 10.0],
                },
                fill: None,
                stroke: true,
                stroke_matrix: None,
                clip: None,
            }]
        );

        // B, B*, b, b*
        let cases = [
            ("B", FillRule::NonZero, false),
            ("B*", FillRule::EvenOdd, false),
            ("b", FillRule::NonZero, true),
            ("b*", FillRule::EvenOdd, true),
        ];
        for (operator, rule, closes) in cases {
            let cmds = compile_str(&format!("0 0 m 10 0 l 10 10 l {operator}")).unwrap();
            let mut expected_ops = vec![PATH_OP_MOVE_TO, PATH_OP_LINE_TO, PATH_OP_LINE_TO];
            if closes {
                expected_ops.push(PATH_OP_CLOSE);
            }
            assert_eq!(
                cmds,
                vec![DrawCommand::Paint {
                    path: PathData {
                        ops: expected_ops,
                        coords: vec![0.0, 0.0, 10.0, 0.0, 10.0, 10.0],
                    },
                    fill: Some(rule),
                    stroke: true,
                    stroke_matrix: None,
                    clip: None,
                }]
            );
        }
    }

    #[test]
    fn bezier_operators_c_v_y_and_consecutive_moveto_work() {
        // Consecutive `m` overrides previous lone `m`.
        // `v` uses currentPoint as first control point; `y` duplicates endpoint.
        let cmds = compile_str(
            "1 2 m 10 20 m 30 40 50 60 70 80 c 90 100 110 120 v 130 140 150 160 y h h S",
        )
        .unwrap();
        assert_eq!(
            cmds,
            vec![DrawCommand::Paint {
                path: PathData {
                    ops: vec![
                        PATH_OP_MOVE_TO,
                        PATH_OP_CURVE_TO,
                        PATH_OP_CURVE_TO,
                        PATH_OP_CURVE_TO,
                        PATH_OP_CLOSE,
                    ],
                    coords: vec![
                        10.0, 20.0, // overridden m
                        30.0, 40.0, 50.0, 60.0, 70.0, 80.0, // c
                        70.0, 80.0, 90.0, 100.0, 110.0, 120.0, // v (cp1 = (70, 80))
                        130.0, 140.0, 150.0, 160.0, 150.0, 160.0, // y (cp2 = end)
                    ],
                },
                fill: None,
                stroke: true,
                stroke_matrix: None,
                clip: None,
            }]
        );
    }

    #[test]
    fn degenerate_closed_moveto_s_is_preserved_for_round_cap_dots() {
        let cmds = compile_str("1 J 5 6 m s").unwrap();
        assert_eq!(
            cmds,
            vec![
                DrawCommand::SetLineCap {
                    cap: LineCap::Round,
                },
                DrawCommand::Paint {
                    path: PathData {
                        ops: vec![PATH_OP_MOVE_TO, PATH_OP_CLOSE],
                        coords: vec![5.0, 6.0],
                    },
                    fill: None,
                    stroke: true,
                    stroke_matrix: None,
                    clip: None,
                },
            ]
        );
    }

    #[test]
    fn path_is_independent_of_q_and_q_restore_and_tracks_v_across_cm() {
        // Construct start under scaled/translated CTM inside q..Q, continue outside,
        // then apply a new CTM and use `v` (which must use the root-space currentPoint).
        let cmds = compile_str(
            "q 2 0 0 2 10 20 cm 0 0 m 5 0 l Q \
             3 0 0 1 1 2 cm 4 5 6 7 v S",
        )
        .unwrap();
        // `0 0 m` under [2,0,0,2,10,20] -> (10, 20)
        // `5 0 l` under [2,0,0,2,10,20] -> (20, 20)
        // Q restores CTM to identity, path remains!
        // `3 0 0 1 1 2 cm` -> CTM = [3,0,0,1,1,2]
        // `4 5 6 7 v`: cp1 = currentPoint = (20, 20);
        //              cp2 = (3*4+1, 1*5+2) = (13, 7);
        //              end = (3*6+1, 1*7+2) = (19, 9)
        assert_eq!(
            cmds,
            vec![DrawCommand::Paint {
                path: PathData {
                    ops: vec![PATH_OP_MOVE_TO, PATH_OP_LINE_TO, PATH_OP_CURVE_TO],
                    coords: vec![10.0, 20.0, 20.0, 20.0, 20.0, 20.0, 13.0, 7.0, 19.0, 9.0],
                },
                fill: None,
                stroke: true,
                stroke_matrix: Some([3.0, 0.0, 0.0, 1.0]),
                clip: None,
            }]
        );
    }

    #[test]
    fn cm_concatenation_order_and_rotated_rect_expansion() {
        // Translate (10, 0), then scale (2, 2): point (3, 0) -> (16, 0).
        let cmds = compile_str("1 0 0 1 10 0 cm 2 0 0 2 0 0 cm 3 0 m 4 0 l S").unwrap();
        assert_eq!(
            cmds,
            vec![DrawCommand::Paint {
                path: PathData {
                    ops: vec![PATH_OP_MOVE_TO, PATH_OP_LINE_TO],
                    coords: vec![16.0, 0.0, 18.0, 0.0],
                },
                fill: None,
                stroke: true,
                stroke_matrix: Some([2.0, 0.0, 0.0, 2.0]),
                clip: None,
            }]
        );

        // Y-flip reflection [1, 0, 0, -1, 0, 100]: axis-aligned rect keeps exact winding
        // via negative height, and unit isometry omits strokeMatrix.
        let flipped = compile_str("1 0 0 -1 0 100 cm 10 20 30 40 re B").unwrap();
        assert_eq!(
            flipped,
            vec![DrawCommand::Paint {
                path: PathData {
                    ops: vec![PATH_OP_RECT],
                    coords: vec![10.0, 80.0, 30.0, -40.0],
                },
                fill: Some(FillRule::NonZero),
                stroke: true,
                stroke_matrix: None,
                clip: None,
            }]
        );

        // 90-degree rotation [0, 1, -1, 0, 0, 0]: rect expands to 4-vertex closed polygon,
        // and unit rotation omits strokeMatrix.
        let rotated = compile_str("0 1 -1 0 0 0 cm 1 2 10 20 re S").unwrap();
        assert_eq!(
            rotated,
            vec![DrawCommand::Paint {
                path: PathData {
                    ops: vec![
                        PATH_OP_MOVE_TO,
                        PATH_OP_LINE_TO,
                        PATH_OP_LINE_TO,
                        PATH_OP_LINE_TO,
                        PATH_OP_CLOSE,
                    ],
                    // (x, y) -> (-y, x)
                    // (1,2)->(-2,1), (11,2)->(-2,11), (11,22)->(-22,11), (1,22)->(-22,1)
                    coords: vec![-2.0, 1.0, -2.0, 11.0, -22.0, 11.0, -22.0, 1.0],
                },
                fill: None,
                stroke: true,
                stroke_matrix: None,
                clip: None,
            }]
        );
    }

    #[test]
    fn deferred_clip_scopes_lazy_save_restore_and_resyncs_styles() {
        let cmds = compile_str(
            "1 0 0 rg \
             0 0 10 10 re f \
             q \
               0 1 0 rg \
               0 0 5 5 re W n \
               0 0 1 rg \
               1 1 2 2 re f \
             Q \
             2 2 3 3 re f",
        )
        .unwrap();

        assert_eq!(
            cmds,
            vec![
                DrawCommand::SetFillColor { rgb: [255, 0, 0] },
                DrawCommand::Paint {
                    path: PathData {
                        ops: vec![PATH_OP_RECT],
                        coords: vec![0.0, 0.0, 10.0, 10.0],
                    },
                    fill: Some(FillRule::NonZero),
                    stroke: false,
                    stroke_matrix: None,
                    clip: None,
                },
                // Save emitted lazily right before clip inside q frame (saves red).
                DrawCommand::Save,
                DrawCommand::Paint {
                    path: PathData {
                        ops: vec![PATH_OP_RECT],
                        coords: vec![0.0, 0.0, 5.0, 5.0],
                    },
                    fill: None,
                    stroke: false,
                    stroke_matrix: None,
                    clip: Some(FillRule::NonZero),
                },
                // Blue fill inside clip scope.
                DrawCommand::SetFillColor { rgb: [0, 0, 255] },
                DrawCommand::Paint {
                    path: PathData {
                        ops: vec![PATH_OP_RECT],
                        coords: vec![1.0, 1.0, 2.0, 2.0],
                    },
                    fill: Some(FillRule::NonZero),
                    stroke: false,
                    stroke_matrix: None,
                    clip: None,
                },
                // Restore pops clip AND reverts Canvas2D fillStyle back to red,
                // so the final red fill does not need another SetFillColor!
                DrawCommand::Restore,
                DrawCommand::Paint {
                    path: PathData {
                        ops: vec![PATH_OP_RECT],
                        coords: vec![2.0, 2.0, 3.0, 3.0],
                    },
                    fill: Some(FillRule::NonZero),
                    stroke: false,
                    stroke_matrix: None,
                    clip: None,
                },
            ]
        );
    }

    #[test]
    fn deferred_clip_combined_with_paint_and_empty_clip() {
        // W* combined with b (close + nonzero fill + stroke + evenodd clip)
        let cmds = compile_str("0 0 m 10 0 l 10 10 l W* b").unwrap();
        assert_eq!(
            cmds,
            vec![DrawCommand::Paint {
                path: PathData {
                    ops: vec![
                        PATH_OP_MOVE_TO,
                        PATH_OP_LINE_TO,
                        PATH_OP_LINE_TO,
                        PATH_OP_CLOSE,
                    ],
                    coords: vec![0.0, 0.0, 10.0, 0.0, 10.0, 10.0],
                },
                fill: Some(FillRule::NonZero),
                stroke: true,
                stroke_matrix: None,
                clip: Some(FillRule::EvenOdd),
            }]
        );

        for op in ["W", "W*"] {
            assert!(compile_str(&format!("q {op} n Q")).unwrap().is_empty());
            let cmds = compile_str(&format!("q 1 2 m {op} n Q")).unwrap();
            assert!(matches!(
                cmds.as_slice(),
                [
                    DrawCommand::Save,
                    DrawCommand::Paint { clip: Some(_), .. },
                    DrawCommand::Restore
                ]
            ));
        }
    }

    #[test]
    fn nested_clips_and_state_resync_after_restore() {
        let cmds = compile_str(
            "q \
               1 0 0 rg \
               0 0 20 20 re f \
               0 0 15 15 re W n \
               q \
                 0 1 0 rg \
                 0 0 10 10 re W* n \
                 0 0 5 5 re f \
               Q \
               1 1 2 2 re f \
             Q \
             3 3 4 4 re f",
        )
        .unwrap();

        assert_eq!(
            cmds,
            vec![
                // Painted red BEFORE the outer clip Save -> Canvas2D outside outer Save has red!
                DrawCommand::SetFillColor { rgb: [255, 0, 0] },
                DrawCommand::Paint {
                    path: PathData {
                        ops: vec![PATH_OP_RECT],
                        coords: vec![0.0, 0.0, 20.0, 20.0],
                    },
                    fill: Some(FillRule::NonZero),
                    stroke: false,
                    stroke_matrix: None,
                    clip: None,
                },
                DrawCommand::Save,
                DrawCommand::Paint {
                    path: PathData {
                        ops: vec![PATH_OP_RECT],
                        coords: vec![0.0, 0.0, 15.0, 15.0],
                    },
                    fill: None,
                    stroke: false,
                    stroke_matrix: None,
                    clip: Some(FillRule::NonZero),
                },
                DrawCommand::Save,
                DrawCommand::Paint {
                    path: PathData {
                        ops: vec![PATH_OP_RECT],
                        coords: vec![0.0, 0.0, 10.0, 10.0],
                    },
                    fill: None,
                    stroke: false,
                    stroke_matrix: None,
                    clip: Some(FillRule::EvenOdd),
                },
                DrawCommand::SetFillColor { rgb: [0, 255, 0] },
                DrawCommand::Paint {
                    path: PathData {
                        ops: vec![PATH_OP_RECT],
                        coords: vec![0.0, 0.0, 5.0, 5.0],
                    },
                    fill: Some(FillRule::NonZero),
                    stroke: false,
                    stroke_matrix: None,
                    clip: None,
                },
                DrawCommand::Restore,
                // Back to red inside outer clip (already red on Canvas2D after inner Restore).
                DrawCommand::Paint {
                    path: PathData {
                        ops: vec![PATH_OP_RECT],
                        coords: vec![1.0, 1.0, 2.0, 2.0],
                    },
                    fill: Some(FillRule::NonZero),
                    stroke: false,
                    stroke_matrix: None,
                    clip: None,
                },
                DrawCommand::Restore,
                // Outer Q restored PDF fill to default black, while Canvas2D still has red!
                // Compiler MUST resync fill back to black.
                DrawCommand::SetFillColor { rgb: [0, 0, 0] },
                DrawCommand::Paint {
                    path: PathData {
                        ops: vec![PATH_OP_RECT],
                        coords: vec![3.0, 3.0, 4.0, 4.0],
                    },
                    fill: Some(FillRule::NonZero),
                    stroke: false,
                    stroke_matrix: None,
                    clip: None,
                },
            ]
        );
    }

    #[test]
    fn colors_device_gray_rgb_cs_sc_and_clamping() {
        let cmds = compile_str(
            "0.5 g 0 0 1 1 re f \
             -0.5 0.5 1.5 rg 0 0 1 1 re f \
             /DeviceRGB cs 0 0 1 1 re f \
             0.2 0.4 0.6 scn 0 0 1 1 re f \
             q /DeviceGray CS 0.25 SC 0 0 1 1 re S Q \
             0.75 G 0 0 1 1 re S \
             /DeviceRGB CS 1 0 0 SC 0 0 1 1 re S",
        )
        .unwrap();

        assert_eq!(
            cmds.iter()
                .filter(|c| matches!(
                    c,
                    DrawCommand::SetFillColor { .. } | DrawCommand::SetStrokeColor { .. }
                ))
                .cloned()
                .collect::<Vec<_>>(),
            vec![
                DrawCommand::SetFillColor {
                    rgb: [128, 128, 128],
                },
                DrawCommand::SetFillColor { rgb: [0, 128, 255] },
                // `/DeviceRGB cs` resets nonstroking color to black!
                DrawCommand::SetFillColor { rgb: [0, 0, 0] },
                DrawCommand::SetFillColor {
                    rgb: [51, 102, 153],
                },
                DrawCommand::SetStrokeColor { rgb: [64, 64, 64] },
                DrawCommand::SetStrokeColor {
                    rgb: [191, 191, 191],
                },
                DrawCommand::SetStrokeColor { rgb: [255, 0, 0] },
            ]
        );
    }

    #[test]
    fn line_style_dash_and_hairline() {
        let cmds = compile_str(
            "0 w 2 J 1 j 4.5 M [3 1.5] -0.5 d 0 0 m 10 0 l S \
             [] 9 d 2.5 w 0 J 0 j 10 M 0 5 m 10 5 l S",
        )
        .unwrap();

        assert_eq!(
            cmds,
            vec![
                DrawCommand::SetLineWidth { width: 0.0 },
                DrawCommand::SetLineCap {
                    cap: LineCap::Square,
                },
                DrawCommand::SetLineJoin {
                    join: LineJoin::Round,
                },
                DrawCommand::SetMiterLimit { limit: 4.5 },
                DrawCommand::SetLineDash {
                    array: vec![3.0, 1.5],
                    phase: -0.5,
                },
                DrawCommand::Paint {
                    path: PathData {
                        ops: vec![PATH_OP_MOVE_TO, PATH_OP_LINE_TO],
                        coords: vec![0.0, 0.0, 10.0, 0.0],
                    },
                    fill: None,
                    stroke: true,
                    stroke_matrix: None,
                    clip: None,
                },
                DrawCommand::SetLineWidth { width: 2.5 },
                DrawCommand::SetLineCap { cap: LineCap::Butt },
                DrawCommand::SetLineJoin {
                    join: LineJoin::Miter,
                },
                DrawCommand::SetMiterLimit { limit: 10.0 },
                DrawCommand::SetLineDash {
                    array: vec![],
                    phase: 0.0,
                },
                DrawCommand::Paint {
                    path: PathData {
                        ops: vec![PATH_OP_MOVE_TO, PATH_OP_LINE_TO],
                        coords: vec![0.0, 5.0, 10.0, 5.0],
                    },
                    fill: None,
                    stroke: true,
                    stroke_matrix: None,
                    clip: None,
                },
            ]
        );
    }

    #[test]
    fn rejects_unhandled_operators_and_resources() {
        let rejected_streams = [
            "BT /F1 12 Tf (hi) Tj ET",
            "/Im0 Do",
            "/GS0 gs",
            "/Sh0 sh",
            "/CS0 cs",
            "/DeviceCMYK cs",
            "/Pattern CS",
            "0 0 0 1 k",
            "0 0 0 1 K",
            "/DeviceRGB cs 1 0 0 /P1 scn",
            "/UnknownIntent ri",
            "-0.1 i",
            "100.5 i",
            "/OC /MC0 BDC EMC",
            "/Span BMC EMC",
            "/Tag MP",
            "BX EX",
            "10 0 d0",
            "10 0 0 0 10 10 d1",
            "unknownOp",
        ];
        for stream in rejected_streams {
            assert!(
                compile_str(stream).is_err(),
                "expected rejection for stream: {stream}"
            );
        }
        // Inline image operator constructed directly
        let inline_img = vec![op("BI", vec![])];
        assert!(compile_paths(&inline_img).is_err());
    }

    #[test]
    fn rejects_ambiguous_or_malformed_paths_clips_and_state() {
        // Missing current point
        assert!(compile_str("10 20 l S").is_err());
        assert!(compile_str("1 2 3 4 5 6 c S").is_err());
        assert!(compile_str("1 2 3 4 v S").is_err());
        assert!(compile_str("1 2 3 4 y S").is_err());

        // Segment after closed subpath without `m`
        assert!(compile_str("0 0 m 10 0 l h 20 20 l S").is_err());
        assert!(compile_str("0 0 10 10 re 20 20 l S").is_err());
        assert!(compile_str("0 0 10 10 re 5 5 10 10 v S").is_err());

        // Ambiguous deferred clip sequences
        assert!(compile_str("0 0 10 10 re W 5 5 10 10 re f").is_err());
        assert!(compile_str("0 0 10 10 re W W* n").is_err());
        assert!(compile_str("0 0 10 10 re W q n Q").is_err());
        assert!(compile_str("q 0 0 10 10 re W Q n").is_err());
        assert!(compile_str("0 0 10 10 re W").is_err());

        // Unbalanced graphics state
        assert!(compile_str("q").is_err());
        assert!(compile_str("Q").is_err());
        assert!(compile_str("q Q Q").is_err());
        assert!(compile_str("q q Q").is_err());

        // Invalid numeric ranges / styles / arity
        assert!(compile_str("-1 w").is_err());
        assert!(compile_str("3 J").is_err());
        assert!(compile_str("-1 j").is_err());
        assert!(compile_str("0 M").is_err());
        assert!(compile_str("-2 M").is_err());
        assert!(compile_str("[0 0] 0 d").is_err());
        assert!(compile_str("[-1 2] 0 d").is_err());
        assert!(compile_str("0 0 0 0 0 0 cm").is_err());
        assert!(compile_str("1 2 2 4 0 0 cm").is_err()); // singular det = 0
        assert!(compile_str("1 0 0 sc").is_err()); // default space is DeviceGray (arity 1)
        assert!(compile_str("/DeviceRGB cs 0.5 sc").is_err()); // arity 3 required
        assert!(compile_str("1 q").is_err());
        assert!(compile_str("1 f").is_err());
    }

    #[test]
    fn rejects_non_finite_operands_and_overflowing_transforms() {
        let nan_move = vec![op("m", vec![Object::Real(f32::NAN), Object::Real(0.0)])];
        assert_eq!(compile_paths(&nan_move), Err("non-finite numeric operand"));

        let inf_width = vec![op("w", vec![Object::Real(f32::INFINITY)])];
        assert_eq!(compile_paths(&inf_width), Err("non-finite numeric operand"));

        let huge = Object::Real(1e30);
        let overflow_cm = vec![
            op(
                "cm",
                vec![
                    huge.clone(),
                    Object::Integer(0),
                    Object::Integer(0),
                    huge.clone(),
                    Object::Integer(0),
                    Object::Integer(0),
                ],
            ),
            op(
                "cm",
                vec![
                    huge.clone(),
                    Object::Integer(0),
                    Object::Integer(0),
                    huge,
                    Object::Integer(0),
                    Object::Integer(0),
                ],
            ),
        ];
        // det = (1e60)^2 = 1e120 is still finite; scale further to trigger overflow.
        assert!(compile_paths(&overflow_cm).is_ok());

        let mut extreme_ops = Vec::new();
        for _ in 0..8 {
            extreme_ops.push(op(
                "cm",
                vec![
                    Object::Real(1e30),
                    Object::Integer(0),
                    Object::Integer(0),
                    Object::Real(1e30),
                    Object::Integer(0),
                    Object::Integer(0),
                ],
            ));
        }
        assert!(compile_paths(&extreme_ops).is_err());
    }

    #[test]
    fn enforces_explicit_work_bounds() {
        // Graphics state depth bound
        let mut deep = Vec::with_capacity((MAX_GRAPHICS_STATE_DEPTH + 1) * 2);
        for _ in 0..=MAX_GRAPHICS_STATE_DEPTH {
            deep.push(op("q", vec![]));
        }
        for _ in 0..=MAX_GRAPHICS_STATE_DEPTH {
            deep.push(op("Q", vec![]));
        }
        assert_eq!(
            compile_paths(&deep),
            Err("graphics state depth limit exceeded")
        );

        // Dash array length bound
        let long_dash = vec![op(
            "d",
            vec![
                Object::Array(vec![Object::Integer(1); MAX_DASH_ARRAY_LEN + 1]),
                Object::Integer(0),
            ],
        )];
        assert_eq!(
            compile_paths(&long_dash),
            Err("line dash array length limit exceeded")
        );

        // Per-path op limit
        let mut huge_path = Vec::with_capacity(MAX_PATH_OPS_PER_PATH + 2);
        huge_path.push(op("m", vec![Object::Integer(0), Object::Integer(0)]));
        for i in 0..MAX_PATH_OPS_PER_PATH {
            huge_path.push(op("l", vec![Object::Integer(i as i64), Object::Integer(1)]));
        }
        huge_path.push(op("S", vec![]));
        assert_eq!(
            compile_paths(&huge_path),
            Err("per-path operator limit exceeded")
        );

        // Draw command limit
        let mut many_paints = Vec::with_capacity((MAX_DRAW_COMMANDS + 1) * 2);
        for _ in 0..=MAX_DRAW_COMMANDS {
            many_paints.push(op(
                "re",
                vec![
                    Object::Integer(0),
                    Object::Integer(0),
                    Object::Integer(1),
                    Object::Integer(1),
                ],
            ));
            many_paints.push(op("f", vec![]));
        }
        assert_eq!(
            compile_paths(&many_paints),
            Err("draw command limit exceeded")
        );

        // Total operations limit
        let too_many_ops = vec![op("n", vec![]); MAX_OPERATIONS + 1];
        assert_eq!(
            compile_paths(&too_many_ops),
            Err("operation count limit exceeded")
        );

        // Cumulative total path ops limit across multiple painted paths (rotated `re` emits 5 ops each)
        let mut many_rotated_rects = Vec::new();
        many_rotated_rects.push(op(
            "cm",
            vec![
                Object::Integer(0),
                Object::Integer(1),
                Object::Integer(-1),
                Object::Integer(0),
                Object::Integer(0),
                Object::Integer(0),
            ],
        ));
        for _ in 0..=(MAX_TOTAL_PATH_OPS / 5) {
            many_rotated_rects.push(op(
                "re",
                vec![
                    Object::Integer(0),
                    Object::Integer(0),
                    Object::Integer(2),
                    Object::Integer(2),
                ],
            ));
            many_rotated_rects.push(op("n", vec![]));
        }
        assert_eq!(
            compile_paths(&many_rotated_rects),
            Err("total path operator limit exceeded")
        );
    }

    #[test]
    fn multi_subpath_donut_dotted_dash_and_color_space_restore() {
        // Multi-subpath donut with even-odd fill + dotted dash `[0 4] 0 d` + color space restored by Q
        let cmds = compile_str(
            "0 0 100 100 re 25 25 50 50 re f* \
             1 J [0 4] 0 d 0 0 m 20 0 l S \
             /DeviceRGB cs q 0.5 g 0 0 1 1 re f Q 0 1 0 sc 0 0 1 1 re f",
        )
        .unwrap();

        assert_eq!(
            cmds,
            vec![
                DrawCommand::Paint {
                    path: PathData {
                        ops: vec![PATH_OP_RECT, PATH_OP_RECT],
                        coords: vec![0.0, 0.0, 100.0, 100.0, 25.0, 25.0, 50.0, 50.0],
                    },
                    fill: Some(FillRule::EvenOdd),
                    stroke: false,
                    stroke_matrix: None,
                    clip: None,
                },
                DrawCommand::SetLineCap {
                    cap: LineCap::Round,
                },
                DrawCommand::SetLineDash {
                    array: vec![0.0, 4.0],
                    phase: 0.0,
                },
                DrawCommand::Paint {
                    path: PathData {
                        ops: vec![PATH_OP_MOVE_TO, PATH_OP_LINE_TO],
                        coords: vec![0.0, 0.0, 20.0, 0.0],
                    },
                    fill: None,
                    stroke: true,
                    stroke_matrix: None,
                    clip: None,
                },
                DrawCommand::SetFillColor {
                    rgb: [128, 128, 128],
                },
                DrawCommand::Paint {
                    path: PathData {
                        ops: vec![PATH_OP_RECT],
                        coords: vec![0.0, 0.0, 1.0, 1.0],
                    },
                    fill: Some(FillRule::NonZero),
                    stroke: false,
                    stroke_matrix: None,
                    clip: None,
                },
                DrawCommand::SetFillColor { rgb: [0, 255, 0] },
                DrawCommand::Paint {
                    path: PathData {
                        ops: vec![PATH_OP_RECT],
                        coords: vec![0.0, 0.0, 1.0, 1.0],
                    },
                    fill: Some(FillRule::NonZero),
                    stroke: false,
                    stroke_matrix: None,
                    clip: None,
                },
            ]
        );
    }

    #[test]
    fn multiple_clips_in_one_q_frame_emit_only_one_save_restore() {
        let cmds = compile_str(
            "q \
               q \
                 0 0 50 50 re W n \
                 10 10 20 20 re W* n \
                 0 0 100 100 re f \
               Q \
             Q",
        )
        .unwrap();

        let saves = cmds
            .iter()
            .filter(|c| matches!(c, DrawCommand::Save))
            .count();
        let restores = cmds
            .iter()
            .filter(|c| matches!(c, DrawCommand::Restore))
            .count();
        assert_eq!(saves, 1);
        assert_eq!(restores, 1);
    }

    #[test]
    fn json_serialization_matches_compact_canvas2d_schema() {
        let cmds = compile_str(
            "q \
               0 0 100 100 re W n \
               1 0 0 rg \
               0 0 1 RG \
               2 w 1 J 2 j 5 M [4 2] 1 d \
               2 0 0 1 10 20 cm \
               0 0 10 10 re B* \
             Q",
        )
        .unwrap();

        let json: serde_json::Value = serde_json::to_value(&cmds).unwrap();
        assert_eq!(
            json,
            serde_json::json!([
                { "op": "save" },
                {
                    "op": "paint",
                    "path": { "ops": [3], "coords": [0.0, 0.0, 100.0, 100.0] },
                    "clip": "nonzero"
                },
                { "op": "setFillColor", "rgb": [255, 0, 0] },
                { "op": "setStrokeColor", "rgb": [0, 0, 255] },
                { "op": "setLineWidth", "width": 2.0 },
                { "op": "setLineCap", "cap": "round" },
                { "op": "setLineJoin", "join": "bevel" },
                { "op": "setMiterLimit", "limit": 5.0 },
                { "op": "setLineDash", "array": [4.0, 2.0], "phase": 1.0 },
                {
                    "op": "paint",
                    "path": { "ops": [3], "coords": [10.0, 20.0, 20.0, 10.0] },
                    "fill": "evenodd",
                    "stroke": true,
                    "strokeMatrix": [2.0, 0.0, 0.0, 1.0]
                },
                { "op": "restore" }
            ])
        );
    }

    #[test]
    fn validates_flatness_and_rendering_intent_across_save_restore() {
        let cmds = compile_str(
            "0 i /AbsoluteColorimetric ri \
             q 100 i /Perceptual ri 0 0 10 10 re f Q \
             q 1.5 i /Saturation ri 5 5 10 10 re S Q \
             /RelativeColorimetric ri",
        )
        .unwrap();
        assert_eq!(cmds.len(), 2);

        for invalid in [
            "-0.01 i",
            "100.01 i",
            "/Flat i",
            "1 2 i",
            "/BogusIntent ri",
            "1 ri",
            "/Perceptual /Saturation ri",
        ] {
            assert!(
                compile_str(invalid).is_err(),
                "expected rejection for: {invalid}"
            );
        }
    }
}
