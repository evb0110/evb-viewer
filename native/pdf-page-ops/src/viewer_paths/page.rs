//! Page execution. PDF text parameters are graphics state and participate in
//! q/Q. Text and line matrices instead belong to the current BT/ET object.
use super::{
    fonts::Fonts, parse_f64, Compiler, DrawCommand, FillRule, Matrix2D, MAX_GRAPHICS_STATE_DEPTH,
    MAX_OPERATIONS,
};
use crate::pdf_source::{ByteSource, SourcePdf};
use crate::types::PdfObjectSource;
use crate::viewer_resources::images::{
    MAX_IMAGE_PIXELS, MAX_VIEWER_IMAGE_USES_PER_PAGE, MAX_VIEWER_UNIQUE_IMAGES_PER_PAGE,
};
use crate::viewer_resources::{
    Form, Resources, ViewerOptionalContent, MAX_CONTENT_BYTES, MAX_FORM_DEPTH,
};
use lopdf::{content::Operation, Object, ObjectId};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

type Outcome<T> = Result<T, &'static str>;

#[derive(Clone, Debug)]
pub(super) struct TextState {
    font: Option<usize>,
    size: f64,
    char_space: f64,
    word_space: f64,
    horizontal: f64,
    leading: f64,
    rise: f64,
    invisible: bool,
}

impl Default for TextState {
    fn default() -> Self {
        Self {
            font: None,
            size: 0.,
            char_space: 0.,
            word_space: 0.,
            horizontal: 1.,
            leading: 0.,
            rise: 0.,
            invisible: false,
        }
    }
}

struct Cursor {
    text: Matrix2D,
    line: Matrix2D,
}

impl Matrix2D {
    fn as_array(self) -> [f64; 6] {
        [self.a, self.b, self.c, self.d, self.e, self.f]
    }

    fn translate(&mut self, x: f64, y: f64) -> Outcome<()> {
        [self.e, self.f] = self.transform_point(x, y)?;
        Ok(())
    }
}

struct Page<'a, S> {
    pdf: &'a SourcePdf<S>,
    drawing: Compiler,
    fonts: Fonts<'a>,
    font_slots: Vec<(&'a Object, Option<usize>)>,
    cursor: Option<Cursor>,
    text_block_all_invisible: bool,
    marked: usize,
    glyphs_left: usize,
    image_uses: usize,
    images: HashSet<String>,
    pixels_left: u64,
    visibility: ViewerOptionalContent,
    forms: HashMap<ObjectId, Rc<Form<'a>>>,
    active: Vec<ObjectId>,
    calls_left: usize,
    operations_left: usize,
    content_left: usize,
    expanded_left: usize,
}

pub(crate) fn compile_page<'a, S: ByteSource>(
    pdf: &'a SourcePdf<S>,
    resources: &Resources<'a>,
    operations: &[Operation],
    bytes: usize,
) -> Outcome<Vec<DrawCommand>> {
    let mut page = Page {
        pdf,
        drawing: Compiler::new(),
        fonts: Fonts::new(),
        font_slots: Vec::new(),
        cursor: None,
        text_block_all_invisible: false,
        marked: 0,
        glyphs_left: 65_536,
        image_uses: 0,
        images: HashSet::new(),
        pixels_left: MAX_IMAGE_PIXELS,
        visibility: ViewerOptionalContent::read(&pdf.document),
        forms: HashMap::new(),
        active: Vec::new(),
        calls_left: 256,
        operations_left: MAX_OPERATIONS,
        content_left: MAX_CONTENT_BYTES
            .checked_sub(bytes)
            .ok_or("page stream too large")?,
        expanded_left: 2 * 1024 * 1024,
    };
    page.execute_stream(resources, operations, bytes)?;
    page.drawing.finish()
}

impl<'a, S: ByteSource> Page<'a, S> {
    fn cursor(&mut self) -> Outcome<&mut Cursor> {
        self.cursor.as_mut().ok_or("text operator outside BT")
    }

    fn next_line(&mut self, x: f64, y: f64) -> Outcome<()> {
        let cursor = self.cursor()?;
        cursor.line.translate(x, y)?;
        cursor.text = cursor.line;
        Ok(())
    }

    fn select_font_lazy(&mut self, resources: &Resources<'a>, name: &[u8]) -> Outcome<usize> {
        let doc = &self.pdf.document;
        let object = resources
            .dictionary
            .and_then(|d| d.get_deref(b"Font", doc).ok())
            .and_then(|v| v.as_dict().ok())
            .and_then(|fonts| fonts.get(name).ok())
            .ok_or("missing font resource")?;
        let resolved = doc.resolved(object).map_err(|_| "unresolved font")?;
        if let Some(slot) = self
            .font_slots
            .iter()
            .position(|(existing, _)| std::ptr::eq(*existing, resolved))
        {
            return Ok(slot);
        }
        let slot = self.font_slots.len();
        self.font_slots.push((resolved, None));
        Ok(slot)
    }

    fn resolve_font(&mut self, slot: usize) -> Outcome<usize> {
        if let Some(index) = self.font_slots[slot].1 {
            return Ok(index);
        }
        let object = self.font_slots[slot].0;
        let index = self.fonts.select(&self.pdf.document, object)?;
        self.font_slots[slot].1 = Some(index);
        Ok(index)
    }

    fn show(&mut self, bytes: &[u8]) -> Outcome<()> {
        let state = self.drawing.state.text.clone();
        let slot = state.font.ok_or("missing font selection")?;
        let _ = self.cursor.as_ref().ok_or("text outside BT")?;
        if self.text_block_all_invisible {
            return Ok(());
        }
        let index = self.resolve_font(slot)?;
        let current = self.cursor.as_mut().ok_or("text outside BT")?;
        if bytes.len() > 2 * self.glyphs_left {
            return Err("too many glyphs");
        }
        let glyphs = self
            .fonts
            .metrics(index)
            .glyphs(bytes)
            .map_err(|_| "invalid text encoding")?;
        self.glyphs_left = self
            .glyphs_left
            .checked_sub(glyphs.len())
            .ok_or("too many glyphs")?;
        for (code, _) in glyphs {
            let metrics = self.fonts.metrics(index);
            let width = metrics.width(code).map_err(|_| "unknown width")?;
            let word = if metrics.word_spacing_applies(code) {
                state.word_space
            } else {
                0.
            };
            if !state.invisible && state.size != 0. && state.horizontal != 0. {
                if let Some((index, units)) =
                    self.fonts
                        .outline(self.pdf, &mut self.drawing, index, code)?
                {
                    let scale = state.size / units;
                    let glyph = Matrix2D {
                        a: scale * state.horizontal,
                        d: scale,
                        f: state.rise,
                        ..Matrix2D::IDENTITY
                    };
                    let matrix = glyph
                        .concat_onto(current.text)?
                        .concat_onto(self.drawing.state.ctm)?;
                    self.drawing.sync_fill_state()?;
                    self.drawing.emit(DrawCommand::DrawGlyph {
                        index,
                        matrix: matrix.as_array(),
                    })?;
                }
            }
            let advance = (width * state.size / 1000. + state.char_space + word) * state.horizontal;
            current.text.translate(advance, 0.)?;
        }
        Ok(())
    }

    fn execute_stream(
        &mut self,
        resources: &Resources<'a>,
        operations: &[Operation],
        bytes: usize,
    ) -> Outcome<()> {
        self.operations_left = self
            .operations_left
            .checked_sub(operations.len())
            .ok_or("page operation limit exceeded")?;
        self.expanded_left = self
            .expanded_left
            .checked_sub(bytes)
            .ok_or("expanded content limit exceeded")?;
        let depth = self.drawing.stack.len();
        let marked = self.marked;
        for (index, op) in operations.iter().enumerate() {
            // No form can pop the outer q frame, or close a caller's tag,
            // even if it later pushes a replacement frame.
            if (op.operator == "Q" && self.drawing.stack.len() == depth)
                || (op.operator == "EMC" && self.marked == marked)
            {
                return Err("graphics state or marked content underflow");
            }
            if op.operator == "BT" && op.operands.is_empty() && self.cursor.is_none() {
                self.text_block_all_invisible = text_block_is_purely_invisible(
                    &operations[index + 1..],
                    self.drawing.state.text.invisible,
                );
            }
            self.execute(resources, op)?;
        }
        if self.cursor.is_some() || self.marked != marked || self.drawing.stack.len() != depth {
            return Err("unbalanced page content");
        }
        Ok(())
    }

    fn paint_xobject(&mut self, resources: &Resources<'a>, name: &[u8]) -> Outcome<()> {
        let doc = &self.pdf.document;
        let (id, stream) = resources.xobject(doc, name)?;
        let kind = stream
            .dict
            .get_deref(b"Subtype", doc)
            .and_then(Object::as_name)
            .map_err(|_| "missing XObject type")?;
        if kind == b"Image" {
            return self.paint_image(resources, name);
        }
        if kind != b"Form" {
            return Err("unknown XObject type");
        }
        if self.active.len() >= MAX_FORM_DEPTH || self.active.contains(&id) {
            return Err("form cycle or depth limit");
        }
        self.calls_left = self
            .calls_left
            .checked_sub(1)
            .ok_or("too many form invocations")?;
        if !self.visibility.form_visible(doc, &stream.dict)? {
            return Ok(());
        }
        let form = if let Some(entry) = self.forms.get(&id) {
            Rc::clone(entry)
        } else {
            let form = Rc::new(Form::read(self.pdf, id, stream, self.content_left)?);
            self.content_left = self
                .content_left
                .checked_sub(form.bytes)
                .ok_or("content byte limit")?;
            self.forms.insert(id, Rc::clone(&form));
            form
        };
        let own = resources.form_scope(doc, name, form.stream)?;
        let [a, b, c, d, e, f] = form.matrix;
        let [x0, y0, x1, y1] = form.bbox;
        self.drawing.push_state()?;
        let ctm = Matrix2D { a, b, c, d, e, f }.concat_onto(self.drawing.state.ctm)?;
        self.drawing.state.ctm = ctm;
        self.drawing.path.rect(
            ctm,
            x0.min(x1),
            y0.min(y1),
            (x1 - x0).abs(),
            (y1 - y0).abs(),
        )?;
        self.drawing.path.set_pending_clip(FillRule::NonZero)?;
        self.drawing.paint_path(false, None, false)?;
        self.active.push(id);
        self.execute_stream(
            own.as_ref().unwrap_or(resources),
            &form.operations,
            form.bytes,
        )?;
        self.active.pop();
        if !self.drawing.path.data.ops.is_empty() || self.drawing.path.pending_clip.is_some() {
            return Err("unpainted path at end of form");
        }
        self.drawing.pop_state()
    }

    fn paint_image(&mut self, resources: &Resources<'a>, name: &[u8]) -> Outcome<()> {
        self.image_uses += 1;
        if self.image_uses > MAX_VIEWER_IMAGE_USES_PER_PAGE {
            return Err("page image use limit");
        }
        let image = resources.image(self.pdf, name, self.drawing.state.ctm.as_array())?;
        if let DrawCommand::Image {
            ref resource,
            width,
            height,
            mask,
            ..
        } = image
        {
            if self.images.insert(resource.clone()) {
                if self.images.len() > MAX_VIEWER_UNIQUE_IMAGES_PER_PAGE {
                    return Err("page image resource limit");
                }
                self.pixels_left = self
                    .pixels_left
                    .checked_sub(u64::from(width) * u64::from(height))
                    .ok_or("page image pixel limit")?;
            }
            if mask {
                self.drawing.sync_fill_state()?;
            } else {
                self.drawing.sync_image_state()?;
            }
        }
        self.drawing.emit(image)
    }

    fn execute(&mut self, resources: &Resources<'a>, operation: &Operation) -> Outcome<()> {
        let doc = &self.pdf.document;
        let args = operation.operands.as_slice();
        let op = operation.operator.as_str();
        let text = &mut self.drawing.state.text;
        match (op, args) {
            ("BT", [])
                if self.cursor.is_none()
                    && self.drawing.path.data.ops.is_empty()
                    && self.drawing.path.pending_clip.is_none() =>
            {
                self.cursor = Some(Cursor {
                    text: Matrix2D::IDENTITY,
                    line: Matrix2D::IDENTITY,
                });
            }
            ("ET", []) if self.cursor.is_some() => {
                self.cursor = None;
                self.text_block_all_invisible = false;
            }
            ("Tf", [Object::Name(name), size]) => {
                let slot = self.select_font_lazy(resources, name)?;
                let size = parse_f64(size)?;
                let text = &mut self.drawing.state.text;
                text.font = Some(slot);
                text.size = size;
            }
            ("Tc", [value]) => text.char_space = parse_f64(value)?,
            ("Tw", [value]) => text.word_space = parse_f64(value)?,
            ("Tz", [value]) => text.horizontal = parse_f64(value)? / 100.,
            ("TL", [value]) => text.leading = parse_f64(value)?,
            ("Ts", [value]) => text.rise = parse_f64(value)?,
            ("Tr", [Object::Integer(0)]) => text.invisible = false,
            ("Tr", [Object::Integer(3)]) => text.invisible = true,
            ("Tm", args) => {
                let matrix = Matrix2D::from_operands(args)?;
                *self.cursor()? = Cursor {
                    text: matrix,
                    line: matrix,
                };
            }
            ("Td" | "TD", [x, y]) => {
                let (x, y) = (parse_f64(x)?, parse_f64(y)?);
                if op == "TD" {
                    text.leading = -y;
                }
                self.next_line(x, y)?;
            }
            ("T*", []) => {
                let leading = text.leading;
                self.next_line(0., -leading)?;
            }
            ("Tj" | "'", [Object::String(bytes, _)]) => {
                if op == "'" {
                    let leading = text.leading;
                    self.next_line(0., -leading)?;
                }
                self.show(bytes)?;
            }
            ("\"", [word, character, Object::String(bytes, _)]) => {
                text.word_space = parse_f64(word)?;
                text.char_space = parse_f64(character)?;
                let leading = text.leading;
                self.next_line(0., -leading)?;
                self.show(bytes)?;
            }
            ("TJ", [Object::Array(items)]) if self.cursor.is_some() && items.len() <= 65_536 => {
                if self.text_block_all_invisible {
                    for item in items {
                        if matches!(item, Object::String(_, _)) {
                            let _ = self
                                .drawing
                                .state
                                .text
                                .font
                                .ok_or("missing font selection")?;
                        } else {
                            let _ = parse_f64(item)?;
                        }
                    }
                } else {
                    let adjust = -text.size * text.horizontal / 1000.;
                    for item in items {
                        if let Object::String(bytes, _) = item {
                            self.show(bytes)?;
                        } else {
                            self.cursor()?
                                .text
                                .translate(parse_f64(item)? * adjust, 0.)?;
                        }
                    }
                }
            }
            ("BMC" | "MP", [Object::Name(tag)])
            | ("BDC" | "DP", [Object::Name(tag), Object::Name(_) | Object::Dictionary(_)])
                if tag != b"OC" =>
            {
                if matches!(op, "BMC" | "BDC") {
                    self.marked += 1;
                    if self.marked > MAX_GRAPHICS_STATE_DEPTH {
                        return Err("marked content nesting limit");
                    }
                }
            }
            ("EMC", []) if self.marked > 0 => self.marked -= 1,
            ("gs", [Object::Name(name)]) => {
                let update = resources.graphics_state(doc, name)?;
                self.drawing.apply_ext_g_state(update);
            }
            ("Do", [Object::Name(name)])
                if self.cursor.is_none()
                    && self.drawing.path.data.ops.is_empty()
                    && self.drawing.path.pending_clip.is_none() =>
            {
                self.paint_xobject(resources, name)?
            }
            _ => {
                if self.cursor.is_some()
                    && !matches!(
                        op,
                        "g" | "G"
                            | "rg"
                            | "RG"
                            | "cs"
                            | "CS"
                            | "sc"
                            | "SC"
                            | "scn"
                            | "SCN"
                            | "q"
                            | "Q"
                            | "cm"
                            | "w"
                            | "j"
                            | "J"
                            | "d"
                            | "M"
                            | "i"
                            | "ri"
                    )
                {
                    return Err("unsupported text object operator");
                }
                self.drawing.execute(operation)?;
            }
        }
        Ok(())
    }
}

/// Returns `true` when the `BT..ET` block starting at `rest` contains no visible
/// text-showing operators and no `q`/`Q` state changes that could restore a
/// visible rendering mode.
fn text_block_is_purely_invisible(rest: &[Operation], initial_invisible: bool) -> bool {
    let mut invisible = initial_invisible;
    for op in rest {
        match op.operator.as_str() {
            "ET" => return true,
            "BT" | "q" | "Q" => return false,
            "Tr" => match op.operands.as_slice() {
                [Object::Integer(3)] => invisible = true,
                _ => return false,
            },
            "Tj" | "TJ" | "'" | "\"" => {
                if !invisible {
                    return false;
                }
            }
            _ => {}
        }
    }
    false
}
