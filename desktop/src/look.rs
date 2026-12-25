//! What is inside the produced XPS and PDF files.
use hayro_interpret::font::GlyphRun;
use hayro_interpret::hayro_syntax::Pdf;
use hayro_interpret::kurbo::{Affine, BezPath, Rect};
use hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps,
    InterpreterCache, InterpreterSettings, SoftMask, interpret_page,
};
use std::io::Read;

pub struct Part {
    pub name: String,
    pub packed: u64,
    pub data: Vec<u8>,
}

pub fn parts(path: &str) -> Vec<Part> {
    let Ok(file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let mut zip = match zip::ZipArchive::new(file) {
        Ok(zip) => zip,
        Err(error) => {
            println!("  not a readable package: {error}");
            return Vec::new();
        }
    };
    (0..zip.len())
        .filter_map(|i| {
            let mut entry = zip.by_index(i).ok()?;
            let mut data = Vec::new();
            entry.read_to_end(&mut data).ok()?;
            Some(Part {
                name: entry.name().to_owned(),
                packed: entry.compressed_size(),
                data,
            })
        })
        .collect()
}

/// Joins parts written in pieces ("x.fpage/[0].piece").
pub fn joined(parts: Vec<Part>) -> Vec<Part> {
    let mut out: Vec<Part> = Vec::new();
    for part in parts {
        let name = part.name.split("/[").next().unwrap_or("").to_owned();
        match out.iter_mut().find(|p| p.name == name) {
            Some(p) => {
                p.data.extend(part.data);
                p.packed += part.packed;
            }
            None => out.push(Part { name, ..part }),
        }
    }
    out
}

pub fn text(data: &[u8]) -> String {
    if data.starts_with(&[0xFF, 0xFE]) {
        let units: Vec<u16> = data[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(data).into_owned()
    }
}

pub fn markup(page: &str) -> String {
    [
        "Glyphs",
        "Path",
        "Canvas",
        "ImageBrush",
        "VisualBrush",
        "LinearGradientBrush",
        "RadialGradientBrush",
    ]
    .iter()
    .map(|tag| {
        let n =
            page.matches(&format!("<{tag} ")).count() + page.matches(&format!("<{tag}>")).count();
        format!("{tag} {n}")
    })
    .chain([format!(
        "OpacityMask {}",
        page.matches(".OpacityMask>").count() / 2 + page.matches("OpacityMask=").count()
    )])
    .collect::<Vec<_>>()
    .join(", ")
}

/// The whole tag of each picture brush, short enough for a log.
pub fn pictures(page: &str) -> Vec<String> {
    page.match_indices("<ImageBrush")
        .take(3)
        .map(|(i, _)| page[i..].chars().take(420).collect())
        .collect()
}

#[derive(Default)]
struct Count {
    glyphs: usize,
    type3: usize,
    paths: usize,
    clips: usize,
    groups: usize,
    images: Vec<String>,
}
impl<'a> Device<'a> for Count {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {
        self.paths += 1;
    }
    fn push_clip_path(&mut self, _: &ClipPath) {
        self.clips += 1;
    }
    fn push_transparency_group(
        &mut self,
        _: f32,
        _: Option<SoftMask<'a>>,
        _: BlendMode,
        _: bool,
        _: bool,
    ) {
        self.groups += 1;
    }
    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, _: DrawProps<'a>, _: &DrawMode) {
        for glyph in run.glyphs() {
            match &**glyph {
                hayro_interpret::font::Glyph::Outline(_) => self.glyphs += 1,
                hayro_interpret::font::Glyph::Type3(_) => self.type3 += 1,
            }
        }
    }
    fn draw_image(&mut self, image: Image<'a, '_>, props: ImageDrawProps<'a>) {
        let box_ = props.transform.transform_rect_bbox(Rect::new(
            0.0,
            0.0,
            f64::from(image.width()),
            f64::from(image.height()),
        ));
        self.images.push(format!(
            "{}x{} on {:.0}x{:.0} pt = {:.0} dpi {:?}",
            image.width(),
            image.height(),
            box_.width(),
            box_.height(),
            f64::from(image.width()) / box_.width().max(0.01) * 72.0,
            image.stream().filters()
        ));
    }
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}
}

pub fn pdf(path: &str) {
    let data = std::fs::read(path).unwrap_or_default();
    let Ok(pdf) = Pdf::new(data) else {
        println!("  not a readable PDF");
        return;
    };
    println!("  PDF pages {}", pdf.pages().len());
    for (i, page) in pdf.pages().iter().enumerate().take(24) {
        let mut count = Count::default();
        let (w, h) = page.render_dimensions();
        let mut context = Context::new(
            Affine::new(page.initial_transform(true).as_coeffs()),
            Rect::new(0.0, 0.0, f64::from(w), f64::from(h)),
            &InterpreterCache::new(),
            page.xref(),
            InterpreterSettings::default(),
        );
        interpret_page(page, &mut context, &mut count);
        println!(
            "  pdf page {} {w}x{h}: glyphs {}, type3 {}, paths {}, clips {}, groups {}, images {} {:?}",
            i + 1,
            count.glyphs,
            count.type3,
            count.paths,
            count.clips,
            count.groups,
            count.images.len(),
            count.images.iter().take(3).collect::<Vec<_>>()
        );
    }
}
