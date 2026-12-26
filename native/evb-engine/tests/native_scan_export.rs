#![cfg(not(any(target_family = "wasm", target_os = "android")))]

use evb_engine::{run, Control};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    io::{Cursor, Write as _},
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

#[path = "native_scan_export/format_matrix.rs"]
mod format_matrix;

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "evb-native-scan-export-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn job(
    root: &Path,
    name: &str,
    inputs: &[PathBuf],
    kind: &str,
    options: Value,
) -> (Vec<u8>, Value) {
    let event = event(root, name, inputs, kind, options, 2048);
    assert_eq!(event["type"], "result", "{name}: {event}");
    let result = &event["result"];
    let output = fs::read(root.join(name).join(result["output"].as_str().unwrap())).unwrap();
    (output, result["report"].clone())
}
fn event(
    root: &Path,
    name: &str,
    inputs: &[PathBuf],
    kind: &str,
    options: Value,
    memory_mb: u32,
) -> Value {
    let scratch = root.join(name);
    let request = json!({"inputs": inputs, "scratch": scratch, "job": {"kind":kind, "options":options}, "cores":1, "memoryMb":memory_mb});
    serde_json::to_value(run(
        &serde_json::to_vec(&request).unwrap(),
        &Control::default(),
        &|_, _| {},
    ))
    .unwrap()
}
fn export(root: &Path, name: &str, input: &Path, format: &str) -> Vec<u8> {
    let (bytes, report) = job(
        root,
        name,
        &[input.to_owned()],
        "image-export",
        json!({"source":"pdf","format":format,"desktop":true}),
    );
    assert!(!report["files"].as_array().unwrap().is_empty());
    bytes
}
fn combine(root: &Path, name: &str, inputs: &[PathBuf], count: u64) -> Vec<u8> {
    let names: Vec<_> = inputs
        .iter()
        .map(|p| p.file_name().unwrap().to_str().unwrap())
        .collect();
    let (bytes, report) = job(root, name, inputs, "images-to-pdf", json!({"names":names}));
    assert_eq!(report["pageCount"], count);
    assert_eq!(
        bytes
            .windows(b"/Subtype /Image".len())
            .filter(|w| *w == b"/Subtype /Image")
            .count(),
        count as usize
    );
    bytes
}
fn save(root: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = root.join(name);
    fs::write(&path, bytes).unwrap();
    path
}
fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut object = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    object.extend_from_slice(data);
    object.extend_from_slice(b"\nendstream");
    object
}
/// Deliberately simple independent PDF factory: one named image; no optimizer or renderer.
// The fixture builder exposes source geometry and independent paint controls.
#[allow(clippy::too_many_arguments)]
fn scan_pdf(
    width: u32,
    height: u32,
    bits: u8,
    channels: u8,
    dpi: f64,
    rotation: u16,
    page_extra: &str,
    before: &str,
    after: &str,
    image_extra: &str,
    pixels: &[u8],
    extras: &[Vec<u8>],
) -> Vec<u8> {
    let w = f64::from(width) * 72.0 / dpi;
    let h = f64::from(height) * 72.0 / dpi;
    let colors = if channels == 1 {
        "DeviceGray"
    } else {
        "DeviceRGB"
    };
    let content = format!("{before}\nq {w:.12} 0 0 {h:.12} 0 0 cm /Im0 Do Q\n{after}");
    let font = if extras
        .last()
        .is_some_and(|object| object.starts_with(b"<< /Type /Font "))
    {
        format!("/Font << /F1 {} 0 R >>", 5 + extras.len())
    } else {
        String::new()
    };
    let mut objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w:.12} {h:.12}] /Rotate {rotation} /Resources << /XObject << /Im0 5 0 R >> {font} >> /Contents 4 0 R {page_extra} >>").into_bytes(),
        stream("",content.as_bytes()),
        stream(&format!("/Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /{colors} /BitsPerComponent {bits} /Interpolate false {image_extra}"),pixels),
    ];
    objects.extend_from_slice(extras);
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, obj) in objects.iter().enumerate() {
        offsets.push(out.len());
        writeln!(out, "{} 0 obj", i + 1).unwrap();
        out.extend_from_slice(obj);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    write!(out, "xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).unwrap();
    for offset in offsets {
        writeln!(out, "{offset:010} 00000 n ").unwrap();
    }
    write!(
        out,
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objects.len() + 1
    )
    .unwrap();
    out
}
fn gray(width: u32, height: u32, seed: u32) -> Vec<u8> {
    (0..height)
        .flat_map(|y| (0..width).map(move |x| 17 + ((x * 13 + y * 29 + seed * 17) % 200) as u8))
        .collect()
}
fn packed(width: u32, height: u32) -> Vec<u8> {
    let stride = width.div_ceil(8) as usize;
    let mut data = vec![0; stride * height as usize];
    for y in 0..height {
        for x in 0..width {
            if (x / 13 + y / 7) % 2 == 0 {
                data[y as usize * stride + x as usize / 8] |= 0x80 >> (x % 8);
            }
        }
    }
    data
}
fn assert_density(actual: (f64, f64), wanted: f64, tolerance: f64) {
    for axis in [actual.0, actual.1] {
        assert!(
            (axis - wanted).abs() <= tolerance,
            "density {actual:?}, wanted {wanted}"
        );
    }
}
fn png(bytes: &[u8]) -> (png::OutputInfo, Option<png::PixelDimensions>, Vec<u8>) {
    let mut reader = png::Decoder::new(Cursor::new(bytes)).read_info().unwrap();
    let density = reader.info().pixel_dims;
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut pixels).unwrap();
    pixels.truncate(info.buffer_size());
    (info, density, pixels)
}
fn assert_png_density(density: Option<png::PixelDimensions>, wanted: f64) {
    let d = density.unwrap();
    assert_eq!(d.unit, png::Unit::Meter);
    assert_density(
        (f64::from(d.xppu) * 0.0254, f64::from(d.yppu) * 0.0254),
        wanted,
        0.03,
    );
}
/// Raw little-endian TIFF input factory, with exact rational density and one strip.
fn input_tiff(
    width: u32,
    height: u32,
    bits: u16,
    channels: u16,
    dpi: (u32, u32),
    pixels: &[u8],
) -> Vec<u8> {
    let n = 12u16;
    let end = 8 + 2 + 12 * u32::from(n) + 4;
    let bit_offset = end;
    let rational_offset = bit_offset + if channels == 3 { 6 } else { 0 };
    let data_offset = rational_offset + 16;
    let mut out = b"II*\x00\x08\x00\x00\x00".to_vec();
    out.extend_from_slice(&n.to_le_bytes());
    for (tag, ty, count, val) in [
        (256u16, 4u16, 1u32, width),
        (257, 4, 1, height),
        (
            258,
            3,
            u32::from(channels),
            if channels == 3 {
                bit_offset
            } else {
                u32::from(bits)
            },
        ),
        (259, 3, 1, 1),
        (262, 3, 1, if channels == 3 { 2 } else { 1 }),
        (273, 4, 1, data_offset),
        (277, 3, 1, u32::from(channels)),
        (278, 4, 1, height),
        (279, 4, 1, pixels.len() as u32),
        (282, 5, 1, rational_offset),
        (283, 5, 1, rational_offset + 8),
        (296, 3, 1, 2),
    ] {
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&ty.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&val.to_le_bytes());
    }
    out.extend_from_slice(&0u32.to_le_bytes());
    if channels == 3 {
        for _ in 0..3 {
            out.extend_from_slice(&bits.to_le_bytes());
        }
    }
    for _ in 0..2 {
        out.extend_from_slice(&dpi.0.to_le_bytes());
        out.extend_from_slice(&dpi.1.to_le_bytes());
    }
    assert_eq!(out.len(), data_offset as usize);
    out.extend_from_slice(pixels);
    out
}
/// Independent classic TIFF IFD reader. Only format facts needed by consumer proof.
#[derive(Debug)]
struct Frame {
    width: u32,
    height: u32,
    bits: u32,
    channels: u32,
    density: (f64, f64),
    rows: u32,
    offsets: Vec<u32>,
    counts: Vec<u32>,
}
fn frames(bytes: &[u8]) -> Vec<Frame> {
    let be = &bytes[..2] == b"MM";
    assert!(be || &bytes[..2] == b"II");
    let u16at = |at: usize| {
        let a = bytes[at..at + 2].try_into().unwrap();
        if be {
            u16::from_be_bytes(a)
        } else {
            u16::from_le_bytes(a)
        }
    };
    let u32at = |at: usize| {
        let a = bytes[at..at + 4].try_into().unwrap();
        if be {
            u32::from_be_bytes(a)
        } else {
            u32::from_le_bytes(a)
        }
    };
    assert_eq!(u16at(2), 42);
    let mut at = u32at(4) as usize;
    let mut result = Vec::new();
    while at != 0 {
        assert!(result.len() < 32, "unexpected output directory cycle");
        let n = u16at(at) as usize;
        let fields: BTreeMap<_, _> = (0..n)
            .map(|i| {
                let p = at + 2 + i * 12;
                (u16at(p), (u16at(p + 2), u32at(p + 4) as usize, p + 8))
            })
            .collect();
        let vals = |tag: u16| {
            let (ty, n, p) = fields[&tag];
            let step = match ty {
                3 => 2,
                4 => 4,
                _ => panic!("unsupported field {tag}: {ty}"),
            };
            let start = if n * step <= 4 { p } else { u32at(p) as usize };
            (0..n)
                .map(|i| {
                    if ty == 3 {
                        u32::from(u16at(start + i * step))
                    } else {
                        u32at(start + i * step)
                    }
                })
                .collect::<Vec<_>>()
        };
        let scalar = |tag: u16| vals(tag)[0];
        let dpi = |tag: u16| {
            let (ty, n, p) = fields[&tag];
            assert_eq!((ty, n), (5, 1));
            let off = u32at(p) as usize;
            f64::from(u32at(off)) / f64::from(u32at(off + 4))
        };
        let bit = vals(258);
        let channels = scalar(277);
        assert_eq!(bit.len(), channels as usize);
        assert!(bit.iter().all(|&b| b == bit[0]));
        let group4 = bit[0] == 1;
        assert_eq!(scalar(259), if group4 { 4 } else { 8 });
        assert_eq!(
            scalar(262),
            match (channels, group4) {
                (3, _) => 2,
                (_, true) => 0,
                _ => 1,
            }
        );
        assert_eq!(scalar(296), 2);
        assert_eq!(fields.contains_key(&317), !group4);
        if !group4 {
            assert_eq!(scalar(317), if bit[0] == 8 { 2 } else { 1 });
        }
        result.push(Frame {
            width: scalar(256),
            height: scalar(257),
            bits: bit[0],
            channels,
            density: (dpi(282), dpi(283)),
            rows: scalar(278),
            offsets: vals(273),
            counts: vals(279),
        });
        at = u32at(at + 2 + n * 12) as usize;
    }
    result
}
// Check the complete native frame contract and independently compare every row.
#[allow(clippy::too_many_arguments)]
fn assert_frame(
    bytes: &[u8],
    f: &Frame,
    width: u32,
    height: u32,
    bits: u32,
    channels: u32,
    density: f64,
    mut row: impl FnMut(u32, &[u8]),
) {
    assert_eq!(
        (f.width, f.height, f.bits, f.channels),
        (width, height, bits, channels),
        "{f:?}"
    );
    assert_density(f.density, density, 0.03);
    assert_eq!(f.offsets.len(), height.div_ceil(f.rows) as usize);
    assert_eq!(f.counts.len(), f.offsets.len());
    let stride = (width as usize * channels as usize * bits as usize).div_ceil(8);
    for (i, (&offset, &count)) in f.offsets.iter().zip(&f.counts).enumerate() {
        let y = i as u32 * f.rows;
        let rows = f.rows.min(height - y);
        let off = offset as usize;
        let end = off + count as usize;
        let raw = if bits == 1 {
            let mut black = vec![0; stride * rows as usize];
            evb_image_codecs::ccitt::decode_g4_rows_slice(
                &bytes[off..end],
                width,
                stride,
                &mut black,
            )
            .unwrap();
            let spare = 0xffu8 << (stride as u32 * 8 - width);
            for row in black.chunks_exact_mut(stride) {
                row.iter_mut().for_each(|byte| *byte = !*byte);
                row[stride - 1] &= spare;
            }
            black
        } else {
            evb_raster_io::inflate_tiff_strip(
                &bytes[off..end],
                stride,
                rows as usize,
                channels as usize,
                bits != 8,
            )
            .unwrap()
        };
        for (j, pixels) in raw.chunks_exact(stride).enumerate() {
            row(y + j as u32, pixels);
        }
    }
}
#[test]
fn native_scan_exports_exact_pixels_and_fractional_density() {
    let dir = Scratch::new();
    let (w, h) = (2330, 3284);
    let dpi = 281.8;
    let pixels = gray(w, h, 0);
    let input = save(
        &dir.0,
        "full-scan.pdf",
        &scan_pdf(w, h, 8, 1, dpi, 0, "", "", "", "", &pixels, &[]),
    );
    let out = export(&dir.0, "full-png", &input, "png");
    let (info, density, decoded) = png(&out);
    assert_eq!(
        (info.width, info.height, info.color_type, info.bit_depth),
        (w, h, png::ColorType::Grayscale, png::BitDepth::Eight)
    );
    assert_png_density(density, dpi);
    assert_eq!(decoded, pixels);
    let out = export(&dir.0, "full-tiff", &input, "tiff");
    let pages = frames(&out);
    assert_eq!(pages.len(), 1);
    assert_frame(&out, &pages[0], w, h, 8, 1, dpi, |y, row| {
        assert_eq!(
            row,
            &pixels[y as usize * w as usize..(y as usize + 1) * w as usize]
        )
    });
}
#[test]
fn native_scan_right_angles_preserve_samples() {
    let dir = Scratch::new();
    let (w, h) = (83, 117);
    let dpi = 281.8;
    let pixels = gray(w, h, 1);
    for rotation in [90u16, 180, 270] {
        let input = save(
            &dir.0,
            "turned.pdf",
            &scan_pdf(w, h, 8, 1, dpi, rotation, "", "", "", "", &pixels, &[]),
        );
        let out = export(&dir.0, &format!("turned-{rotation}"), &input, "png");
        let (info, density, data) = png(&out);
        let (ow, oh) = if rotation == 180 { (w, h) } else { (h, w) };
        assert_eq!(
            (info.width, info.height, info.color_type, info.bit_depth),
            (ow, oh, png::ColorType::Grayscale, png::BitDepth::Eight)
        );
        assert_png_density(density, dpi);
        for y in 0..oh {
            for x in 0..ow {
                let (sx, sy) = match rotation {
                    90 => (y, h - 1 - x),
                    180 => (w - 1 - x, h - 1 - y),
                    270 => (w - 1 - y, x),
                    _ => unreachable!(),
                };
                assert_eq!(
                    data[(y * ow + x) as usize],
                    pixels[(sy * w + sx) as usize],
                    "{rotation} ({x},{y})"
                );
            }
        }
    }
}

#[test]
fn native_scan_visible_paint_refusals_preserve_rendered_content() {
    let dir = Scratch::new();
    let (w, h) = (83, 117);
    let dpi = 281.8;
    let pixels = gray(w, h, 1);
    let width_pt = f64::from(w) * 72.0 / dpi;
    let height_pt = f64::from(h) * 72.0 / dpi;
    let crop = format!("/CropBox [0 0 {} {height_pt}]", width_pt / 2.0);
    let clip = format!("q 0 0 {} {height_pt} re W n", width_pt / 2.0);
    let mark = "1 0 0 rg 2 2 5 5 re f";
    let annot =
        b"<< /Type /Annot /Subtype /Square /Rect [2 2 7 7] /F 4 /AP << /N 7 0 R >> >>".to_vec();
    let ap = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 5 5] /Resources << >>",
        b"1 0 0 rg 0 0 5 5 re f",
    );
    for (name, extra, before, after, objects) in [
        ("crop", crop.as_str(), "", "", vec![]),
        ("clip", "", clip.as_str(), "Q", vec![]),
        ("paint", "", "", mark, vec![]),
        (
            "annotation",
            "/Annots [6 0 R]",
            "",
            "",
            vec![annot.clone(), ap.clone()],
        ),
    ] {
        let input = save(
            &dir.0,
            &format!("{name}.pdf"),
            &scan_pdf(
                w, h, 8, 1, dpi, 0, extra, before, after, "", &pixels, &objects,
            ),
        );
        let out = export(&dir.0, name, &input, "png");
        let (info, density, data) = png(&out);
        // Existing rendered route uses integral DPI and ceiling-size geometry,
        // not the exact source grid. Preserve actual visible crop/clip/paint.
        let d = density.unwrap();
        let used = (f64::from(d.xppu) * 0.0254).round();
        assert!([282., 300.].contains(&used), "{name}: {used}");
        let visible_w = if name == "crop" {
            width_pt / 2.0
        } else {
            width_pt
        };
        assert_eq!(
            (info.width, info.height),
            (
                (visible_w * used / 72.).ceil() as u32,
                (height_pt * used / 72.).ceil() as u32
            ),
            "{name}"
        );
        assert_ne!(
            (info.width, info.height),
            (w, h),
            "{name}: native fast path must not return full source grid"
        );
        if name == "paint" || name == "annotation" {
            assert_eq!(info.color_type, png::ColorType::Rgb);
            assert!(
                data.chunks_exact(3)
                    .any(|p| p[0] > 230 && p[1] < 20 && p[2] < 20),
                "{name}: visible overlay was lost"
            );
        }
        if name == "clip" {
            let channels = info.color_type.samples();
            let x = info.width as usize - 1;
            let y = info.height as usize / 2;
            let i = (y * info.width as usize + x) * channels;
            assert!(
                data[i..i + channels].iter().all(|&b| b == 255),
                "clipped right-hand area must remain white"
            );
        }
    }
}
#[test]
fn mixed_native_tiff_roundtrip_retains_each_page_grid_density_and_samples() {
    let dir = Scratch::new();
    let mut source = Vec::new();
    let mut inputs = Vec::new();
    for i in 0..5 {
        let (w, h) = (73 + i * 4, 103 + i * 6);
        let data = gray(w, h, i);
        let tenths = [2818u32, 2821, 2809, 2832, 2824][i as usize];
        inputs.push(save(
            &dir.0,
            &format!("gray-{i}.tif"),
            &input_tiff(w, h, 8, 1, (tenths, 10), &data),
        ));
        source.push((w, h, 8, 1, f64::from(tenths) / 10.0, data));
    }
    let (w, h) = (479, 673);
    let data = packed(w, h);
    inputs.push(save(
        &dir.0,
        "bitonal.tif",
        &input_tiff(w, h, 1, 1, (1624, 1), &data),
    ));
    source.push((w, h, 1, 1, 1624., data));
    let combined = combine(&dir.0, "mixed-combine", &inputs, 6);
    let pdf = save(&dir.0, "mixed.pdf", &combined);
    let verify = |bytes: &[u8]| {
        let pages = frames(bytes);
        assert_eq!(pages.len(), source.len());
        for (f, (w, h, bits, channels, dpi, data)) in pages.iter().zip(&source) {
            let stride = (*w as usize * *bits as usize * *channels as usize).div_ceil(8);
            assert_frame(bytes, f, *w, *h, *bits, *channels, *dpi, |y, row| {
                let expect = &data[y as usize * stride..(y as usize + 1) * stride];
                if *bits == 1 && *w % 8 != 0 {
                    assert_eq!(&row[..stride - 1], &expect[..stride - 1]);
                    let mask = 0xffu8 << (8 - *w % 8);
                    assert_eq!(row[stride - 1] & mask, expect[stride - 1] & mask);
                } else {
                    assert_eq!(row, expect);
                }
            });
        }
    };
    let out = export(&dir.0, "mixed-export", &pdf, "multipage-tiff");
    verify(&out);
    // One file per page holds the same page as the book, density included.
    let (files, report) = job(
        &dir.0,
        "mixed-separate",
        std::slice::from_ref(&pdf),
        "image-export",
        json!({"source":"pdf","format":"tiff","desktop":true}),
    );
    let report = report["files"].as_array().unwrap();
    assert_eq!(report.len(), source.len());
    for (file, (w, h, bits, channels, dpi, data)) in report.iter().zip(&source) {
        let at = |key: &str| file[key].as_u64().unwrap() as usize;
        let bytes = &files[at("offset")..at("offset") + at("length")];
        let pages = frames(bytes);
        assert_eq!(pages.len(), 1);
        let mut rows = Vec::new();
        assert_frame(
            bytes,
            &pages[0],
            *w,
            *h,
            *bits,
            *channels,
            *dpi,
            |_, row| rows.extend_from_slice(row),
        );
        assert_eq!(&rows, data);
    }
    let exported = save(&dir.0, "mixed-export.tif", &out);
    let pdf2 = save(
        &dir.0,
        "mixed-roundtrip.pdf",
        &combine(&dir.0, "mixed-recombine", &[exported], 6),
    );
    verify(&export(&dir.0, "mixed-reexport", &pdf2, "multipage-tiff"));
}
#[test]
fn native_color_tiff_roundtrip_keeps_three_sample_rgb() {
    let dir = Scratch::new();
    let (w, h) = (43, 31);
    let dpi = 299.52;
    let pixels: Vec<_> = (0..w * h)
        .flat_map(|i| {
            [
                (i % 251) as u8,
                ((i * 3) % 241) as u8,
                ((i * 5) % 239) as u8,
            ]
        })
        .collect();
    let tiff = save(
        &dir.0,
        "color.tif",
        &input_tiff(w, h, 8, 3, (7488, 25), &pixels),
    );
    let pdf = save(
        &dir.0,
        "color.pdf",
        &combine(&dir.0, "color-combine", &[tiff], 1),
    );
    let verify = |bytes: &[u8]| {
        let f = frames(bytes);
        assert_eq!(f.len(), 1);
        let stride = w as usize * 3;
        assert_frame(bytes, &f[0], w, h, 8, 3, dpi, |y, row| {
            assert_eq!(row, &pixels[y as usize * stride..(y as usize + 1) * stride])
        });
    };
    let out = export(&dir.0, "color-export", &pdf, "tiff");
    verify(&out);
    let tiff = save(&dir.0, "color-export.tif", &out);
    let pdf = save(
        &dir.0,
        "color-recombined.pdf",
        &combine(&dir.0, "color-recombine", &[tiff], 1),
    );
    verify(&export(&dir.0, "color-reexport", &pdf, "tiff"));
}
#[test]
#[ignore = "512 MP packed-source integration; run explicitly"]
fn native_packed_scan_at_512mp_ceiling_uses_its_source_grid() {
    let dir = Scratch::new();
    let (w, h) = (32000u32, 16000u32);
    let dpi = 1624.;
    assert_eq!(u64::from(w) * u64::from(h), 512_000_000);
    let mut row = vec![0u8; w as usize / 8];
    let n = row.len() / 4;
    row[..n].fill(255);
    let mut g4 = evb_image_codecs::bilevel::G4RowEncoder::new(Vec::new(), w, h).unwrap();
    for _ in 0..h {
        g4.write_row(&row).unwrap();
    }
    let g4 = g4.finish().unwrap();
    let filter=format!("/Decode [1 0] /Filter /CCITTFaxDecode /DecodeParms << /K -1 /Columns {w} /Rows {h} /BlackIs1 true /EndOfBlock false >>");
    let input = save(
        &dir.0,
        "large.pdf",
        &scan_pdf(w, h, 1, 1, dpi, 0, "", "", "", &filter, &g4, &[]),
    );
    let out = export(&dir.0, "large-export", &input, "multipage-tiff");
    let f = frames(&out);
    assert_eq!(f.len(), 1);
    row.iter_mut().for_each(|b| *b = !*b);
    assert_frame(&out, &f[0], w, h, 1, 1, dpi, |_, actual| {
        assert_eq!(actual, row.as_slice())
    });
    let out = export(&dir.0, "large-png", &input, "png");
    let mut reader = png::Decoder::new(std::io::Cursor::new(out))
        .read_info()
        .unwrap();
    assert_eq!((reader.info().width, reader.info().height), (w, h));
    assert_eq!(reader.info().color_type, png::ColorType::Grayscale);
    assert_eq!(reader.info().bit_depth, png::BitDepth::One);
    for _ in 0..h {
        assert_eq!(reader.next_row().unwrap().unwrap().data(), row.as_slice());
    }
    assert!(reader.next_row().unwrap().is_none());
}

#[test]
fn native_packed_gray_and_sixteen_bit_samples_are_not_downconverted() {
    let dir = Scratch::new();
    let (w, h) = (7u32, 5u32);
    let dpi = 299.52;
    for (bits, channels) in [(2u8, 1u8), (4, 1), (16, 1), (16, 3)] {
        let stride = (w as usize * usize::from(bits) * usize::from(channels)).div_ceil(8);
        let mut pixels = vec![0u8; stride * h as usize];
        if bits < 8 {
            for y in 0..h as usize {
                for x in 0..w as usize {
                    let b = usize::from(bits);
                    let bit = x * b;
                    let sample = ((x * 3 + y * 5) & ((1 << b) - 1)) as u8;
                    pixels[y * stride + bit / 8] |= sample << (8 - b - bit % 8);
                }
            }
        } else {
            for (i, sample) in pixels.chunks_exact_mut(2).enumerate() {
                let value = [0x1234u16, 0xabcd, 0x0001, 0xfedc, 0x80ff][i % 5];
                sample.copy_from_slice(&value.to_be_bytes());
            }
        }
        let input = save(
            &dir.0,
            &format!("native-{bits}-{channels}.pdf"),
            &scan_pdf(w, h, bits, channels, dpi, 0, "", "", "", "", &pixels, &[]),
        );
        let png_out = export(
            &dir.0,
            &format!("native-png-{bits}-{channels}"),
            &input,
            "png",
        );
        let (info, density, raw) = png(&png_out);
        assert_eq!((info.width, info.height), (w, h));
        assert_eq!(
            info.color_type,
            if channels == 1 {
                png::ColorType::Grayscale
            } else {
                png::ColorType::Rgb
            }
        );
        assert_eq!(
            info.bit_depth,
            match bits {
                2 => png::BitDepth::Two,
                4 => png::BitDepth::Four,
                16 => png::BitDepth::Sixteen,
                _ => unreachable!(),
            }
        );
        assert_png_density(density, dpi);
        assert_eq!(
            raw, pixels,
            "PNG must preserve exact source sample words and packed rows"
        );
        let tif = export(
            &dir.0,
            &format!("native-tiff-{bits}-{channels}"),
            &input,
            "tiff",
        );
        let f = frames(&tif);
        assert_eq!(f.len(), 1);
        assert_frame(
            &tif,
            &f[0],
            w,
            h,
            u32::from(bits),
            u32::from(channels),
            dpi,
            |y, row| assert_eq!(row, &pixels[y as usize * stride..(y as usize + 1) * stride]),
        );
    }
}

/// Literal 9-bit codes; a clear code comes before the table would need a tenth bit.
fn lzw(data: &[u8]) -> Vec<u8> {
    let (mut out, mut held, mut bits) = (Vec::new(), 0u32, 0u32);
    let mut code = |code: u32| {
        held = (held << 9) | code;
        bits += 9;
        while bits >= 8 {
            bits -= 8;
            out.push((held >> bits) as u8);
            held &= (1 << bits) - 1;
        }
    };
    for run in data.chunks(200) {
        code(256);
        run.iter().for_each(|&byte| code(byte.into()));
    }
    code(257);
    code(0);
    out
}
fn hex(data: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = data
        .iter()
        .flat_map(|byte| format!("{byte:02x}").into_bytes())
        .collect();
    out.push(b'>');
    out
}

/// Every lossless byte filter, alone or in a chain, keeps the stored samples.
#[test]
fn lzw_and_chained_filters_keep_sixteen_bit_samples() {
    let dir = Scratch::new();
    let (w, h, channels, dpi) = (61u32, 43u32, 3u8, 299.52);
    let stride = w as usize * 6;
    let pixels: Vec<u8> = (0..stride as u32 * h)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 23) as u8)
        .collect();
    // TIFF predictor 2: each sample is stored as its difference from the last pixel.
    let mut differences = pixels.clone();
    for row in differences.chunks_exact_mut(stride) {
        for at in (6..stride).step_by(2).rev() {
            let sample = |at: usize| u16::from_be_bytes([row[at], row[at + 1]]);
            let difference = sample(at).wrapping_sub(sample(at - 6));
            row[at..at + 2].copy_from_slice(&difference.to_be_bytes());
        }
    }
    let run_lengths = |data: &[u8]| {
        let mut out = Vec::new();
        for run in data.chunks(128) {
            out.push(run.len() as u8 - 1);
            out.extend_from_slice(run);
        }
        out.push(128);
        out
    };
    let predicted = format!("<< /Predictor 2 /Colors 3 /BitsPerComponent 16 /Columns {w} >>");
    let cases = [
        ("lzw", "/Filter /LZWDecode".to_owned(), lzw(&pixels)),
        (
            "lzw-predictor",
            format!("/Filter /LZWDecode /DecodeParms {predicted}"),
            lzw(&differences),
        ),
        (
            "hex-lzw-predictor",
            format!("/Filter [/ASCIIHexDecode /LZWDecode] /DecodeParms [null {predicted}]"),
            hex(&lzw(&differences)),
        ),
        (
            "hex-run-length",
            "/Filter [/ASCIIHexDecode /RunLengthDecode]".to_owned(),
            hex(&run_lengths(&pixels)),
        ),
    ];
    for (name, extra, data) in cases {
        let input = save(
            &dir.0,
            &format!("{name}.pdf"),
            &scan_pdf(w, h, 16, channels, dpi, 0, "", "", "", &extra, &data, &[]),
        );
        let (out, report) = job(
            &dir.0,
            &format!("{name}-png"),
            std::slice::from_ref(&input),
            "image-export",
            json!({"source":"pdf","format":"png","desktop":true}),
        );
        let (info, _, raw) = png(&out);
        assert_eq!(
            (info.width, info.height, info.bit_depth),
            (w, h, png::BitDepth::Sixteen),
            "{name}"
        );
        assert!(raw == pixels, "{name}");
        assert!(report.get("eightBitPages").is_none(), "{name}: {report}");
        let tif = export(&dir.0, &format!("{name}-tiff"), &input, "tiff");
        let pages = frames(&tif);
        assert_frame(&tif, &pages[0], w, h, 16, 3, dpi, |y, row| {
            assert!(row == &pixels[y as usize * stride..][..stride], "{name}")
        });
    }
}

/// A picture codec behind a byte filter is read like the same codec alone.
#[test]
fn a_jpeg_scan_behind_a_byte_filter_keeps_its_samples() {
    let dir = Scratch::new();
    let (w, h) = (64u32, 48u32);
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, 90)
        .encode(
            &gray(w, h, 3),
            w as u16,
            h as u16,
            jpeg_encoder::ColorType::Luma,
        )
        .unwrap();
    let mut results = Vec::new();
    for (name, extra, data) in [
        ("plain", "/Filter /DCTDecode", jpeg.clone()),
        (
            "chained",
            "/Filter [/ASCIIHexDecode /DCTDecode]",
            hex(&jpeg),
        ),
    ] {
        let input = save(
            &dir.0,
            &format!("{name}.pdf"),
            &scan_pdf(w, h, 8, 1, 300., 0, "", "", "", extra, &data, &[]),
        );
        let (info, _, raw) = png(&export(&dir.0, name, &input, "png"));
        assert_eq!(info.color_type, png::ColorType::Grayscale, "{name}");
        results.push(raw);
    }
    assert!(results[0] == results[1]);
}

/// Pictures the exact path cannot copy are drawn with 8 bits, and the report says where.
#[test]
fn deep_pages_that_are_drawn_are_named_in_the_report() {
    let dir = Scratch::new();
    let report = |name: &str, pdf: &[u8], format: &str| {
        let input = save(&dir.0, &format!("{name}.pdf"), pdf);
        job(
            &dir.0,
            &format!("{name}-{format}"),
            &[input],
            "image-export",
            json!({"source":"pdf","format":format,"desktop":true}),
        )
        .1
    };
    let (w, h) = (40u32, 30u32);
    let pixels = vec![0x5a; (w * h * 2) as usize];
    let page = |bits: u8, after: &str, data: &[u8]| {
        scan_pdf(w, h, bits, 1, 300., 0, "", "", after, "", data, &[])
    };
    // A line over the scan makes it a drawn page.
    let line = "0 0 m 5 5 l S";
    let jpx = |name: &str| {
        fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../pdf-page-ops/tests/fixtures/scan-raster-jpx")
                .join(name),
        )
        .unwrap()
    };
    for format in ["png", "tiff", "multipage-tiff"] {
        for (name, pdf, named) in [
            ("exact", page(16, "", &pixels), false),
            ("line-16", page(16, line, &pixels), true),
            ("line-8", page(8, line, &pixels[..(w * h) as usize]), false),
            ("jpx-16", jpx("gray16.pdf"), true),
            ("jpx-8", jpx("gray.pdf"), false),
        ] {
            let report = report(name, &pdf, format);
            let wanted = named.then(|| json!([1]));
            assert_eq!(
                report.get("eightBitPages"),
                wanted.as_ref(),
                "{name} {format}: {report}"
            );
        }
    }
    // JPEG holds 8 bits for every page, so there is nothing to point out.
    let jpeg = report("line-16", &page(16, line, &pixels), "jpeg");
    assert!(jpeg.get("eightBitPages").is_none(), "{jpeg}");
}

/// The memory a job may use changes how fast it runs, never what it writes.
#[test]
fn a_tiny_memory_budget_keeps_every_sample_of_a_large_scan() {
    let dir = Scratch::new();
    let dpi = 600.;
    // The second page holds more than 64 MiB of samples.
    for (w, h, channels) in [(4000u32, 5000u32, 1u8), (4000, 3000, 3)] {
        let stride = w as usize * usize::from(channels) * 2;
        let mut pixels = Vec::with_capacity(stride * h as usize);
        for i in 0..w * u32::from(channels) * h {
            pixels.extend_from_slice(&((i.wrapping_mul(40_503) >> 7) as u16).to_be_bytes());
        }
        let input = save(
            &dir.0,
            &format!("deep-{channels}.pdf"),
            &scan_pdf(w, h, 16, channels, dpi, 0, "", "", "", "", &pixels, &[]),
        );
        for format in ["png", "multipage-tiff"] {
            let name = format!("tiny-{channels}-{format}");
            let event = event(
                &dir.0,
                &name,
                std::slice::from_ref(&input),
                "image-export",
                json!({"source":"pdf","format":format,"desktop":true}),
                1,
            );
            assert_eq!(event["type"], "result", "{name}: {event}");
            let output = event["result"]["output"].as_str().unwrap();
            let out = fs::read(dir.0.join(&name).join(output)).unwrap();
            if format == "png" {
                let (info, _, raw) = png(&out);
                assert_eq!(
                    (info.width, info.height, info.bit_depth),
                    (w, h, png::BitDepth::Sixteen)
                );
                assert!(raw == pixels, "{name}");
            } else {
                let pages = frames(&out);
                assert_eq!(pages.len(), 1);
                assert_frame(
                    &out,
                    &pages[0],
                    w,
                    h,
                    16,
                    u32::from(channels),
                    dpi,
                    |y, row| {
                        let at = y as usize * stride;
                        assert!(row == &pixels[at..at + stride], "{name} row {y}");
                    },
                );
            }
        }
    }
}

/// Rows of a scan with 16 bits per color that is above the 256 MiB a held page may have.
fn huge_row(samples: usize, y: usize) -> Vec<u8> {
    (0..samples)
        .flat_map(|x| (((x * 257 + y * 4099) % 65_521) as u16).to_be_bytes())
        .collect()
}
fn deflate_rows(height: usize, mut row: impl FnMut(usize) -> Vec<u8>) -> Vec<u8> {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    for y in 0..height {
        encoder.write_all(&row(y)).unwrap();
    }
    encoder.finish().unwrap()
}

#[test]
fn a_scan_too_large_to_hold_keeps_sixteen_bits_row_by_row() {
    let dir = Scratch::new();
    let dpi = 1200.;
    for (name, side, channels, predictor, format) in [
        ("plain", 11_600usize, 1usize, 1, "tiff"),
        ("png-rows", 11_600, 1, 15, "png"),
        ("differences", 6_700, 3, 2, "multipage-tiff"),
    ] {
        let samples = side * channels;
        let pixel = channels * 2;
        assert!(samples * 2 * side > 256 * 1024 * 1024);
        let (extra, data) = match predictor {
            1 => (String::new(), {
                (0..side).flat_map(|y| huge_row(samples, y)).collect()
            }),
            15 => ("/Decode [1 0]".into(), {
                let mut above = vec![0; samples * 2];
                deflate_rows(side, |y| {
                    let row = huge_row(samples, y);
                    let mut out = vec![1 + (y % 2) as u8];
                    out.extend((0..row.len()).map(|i| match (y % 2, i >= pixel) {
                        (0, true) => row[i].wrapping_sub(row[i - pixel]),
                        (0, false) => row[i],
                        _ => row[i].wrapping_sub(above[i]),
                    }));
                    above = row;
                    out
                })
            }),
            _ => (String::new(), {
                deflate_rows(side, |y| {
                    let row = huge_row(samples, y);
                    let at = |i: usize| u16::from_be_bytes([row[i], row[i + 1]]);
                    (0..row.len())
                        .step_by(2)
                        .flat_map(|i| {
                            let left = if i >= pixel { at(i - pixel) } else { 0 };
                            at(i).wrapping_sub(left).to_be_bytes()
                        })
                        .collect()
                })
            }),
        };
        let filter = if predictor == 1 {
            String::new()
        } else {
            format!(
                "/Filter /FlateDecode /DecodeParms << /Predictor {predictor} /Columns {side} \
                 /Colors {channels} /BitsPerComponent 16 >> {extra}"
            )
        };
        let input = save(
            &dir.0,
            &format!("{name}.pdf"),
            &scan_pdf(
                side as u32,
                side as u32,
                16,
                channels as u8,
                dpi,
                0,
                "",
                "",
                "",
                &filter,
                &data,
                &[],
            ),
        );
        let (out, report) = job(
            &dir.0,
            name,
            std::slice::from_ref(&input),
            "image-export",
            json!({"source":"pdf","format":format,"desktop":true}),
        );
        assert!(report.get("eightBitPages").is_none(), "{name}: {report}");
        if format == "png" {
            let (info, density, raw) = png(&out);
            assert_eq!(
                (info.width, info.height, info.bit_depth),
                (side as u32, side as u32, png::BitDepth::Sixteen)
            );
            assert_png_density(density, dpi);
            assert_eq!(raw.len(), samples * 2 * side);
            for (y, row) in raw.chunks(samples * 2).enumerate() {
                let wanted: Vec<u8> = huge_row(samples, y).iter().map(|byte| !byte).collect();
                assert!(row == wanted, "{name} row {y}");
            }
        } else {
            let pages = frames(&out);
            assert_eq!(pages.len(), 1);
            assert_frame(
                &out,
                &pages[0],
                side as u32,
                side as u32,
                16,
                channels as u32,
                dpi,
                |y, row| assert!(row == huge_row(samples, y as usize), "{name} row {y}"),
            );
        }
    }
}

#[test]
fn a_turned_scan_too_large_to_hold_keeps_its_pixels_with_8_bits_and_is_named() {
    let dir = Scratch::new();
    let (w, h) = (11_600usize, 11_700usize);
    let data = deflate_rows(h, |y| huge_row(w, y));
    let input = save(
        &dir.0,
        "turned.pdf",
        &scan_pdf(
            w as u32,
            h as u32,
            16,
            1,
            1200.,
            90,
            "",
            "",
            "",
            "/Filter /FlateDecode",
            &data,
            &[],
        ),
    );
    let (out, report) = job(
        &dir.0,
        "turned",
        std::slice::from_ref(&input),
        "image-export",
        json!({"source":"pdf","format":"tiff","desktop":true}),
    );
    assert_eq!(report["eightBitPages"], json!([1]), "{report}");
    let pages = frames(&out);
    assert_eq!(pages.len(), 1);
    assert_frame(
        &out,
        &pages[0],
        h as u32,
        w as u32,
        8,
        1,
        1200.,
        |y, row| {
            for (x, &value) in row.iter().enumerate() {
                let deep = ((y as usize * 257 + (h - 1 - x) * 4099) % 65_521) as f64;
                assert_eq!(value, (deep / 257.).round() as u8, "{x},{y}");
            }
        },
    );
}

#[test]
fn a_scan_above_every_limit_is_refused_and_not_made_smaller() {
    let dir = Scratch::new();
    let short = "image stream is shorter than its size";
    // By their size only: the samples are not there.
    for (name, side, bits, channels, rotation, wanted) in [
        ("deep", 9_500, 16, 3, 0, None),
        ("turned", 9_500, 8, 3, 90, None),
        ("damaged", 12_000, 16, 1, 0, Some(short)),
        ("damaged-turned", 12_000, 16, 1, 90, Some(short)),
    ] {
        let input = save(
            &dir.0,
            &format!("{name}.pdf"),
            &scan_pdf(
                side,
                side,
                bits,
                channels,
                600.,
                rotation,
                "",
                "",
                "",
                "",
                &[0; 64],
                &[],
            ),
        );
        let wanted = wanted.map_or_else(
            || {
                format!(
                    "Page 1 is one scan of {side} x {side} pixels with {bits} bits per color. \
                     That is too large to export without losing pixels or colors."
                )
            },
            String::from,
        );
        for format in ["png", "tiff"] {
            let event = event(
                &dir.0,
                &format!("{name}-{format}"),
                std::slice::from_ref(&input),
                "image-export",
                json!({"source":"pdf","format":format,"desktop":true}),
                2048,
            );
            assert_ne!(event["type"], "result", "{name}: {event}");
            assert!(event.to_string().contains(&wanted), "{name}: {event}");
        }
    }
}

/// Color at 600 dpi on A4 is above the 64 MiB a JPEG may be copied with.
#[test]
fn a_large_jpeg_scan_is_drawn_on_its_own_grid() {
    let dir = Scratch::new();
    let (w, h) = (4960u16, 7016u16);
    let mut pixels = Vec::with_capacity(usize::from(w) * usize::from(h) * 3);
    for y in 0..u32::from(h) {
        for x in 0..u32::from(w) {
            pixels.extend_from_slice(&[(x / 32) as u8, (y / 32) as u8, 90]);
        }
    }
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, 95)
        .encode(&pixels, w, h, jpeg_encoder::ColorType::Rgb)
        .unwrap();
    let input = save(
        &dir.0,
        "large-jpeg.pdf",
        &scan_pdf(
            w.into(),
            h.into(),
            8,
            3,
            600.,
            0,
            "",
            "",
            "",
            "/Filter /DCTDecode",
            &jpeg,
            &[],
        ),
    );
    let out = export(&dir.0, "large-jpeg", &input, "png");
    let (info, density, raw) = png(&out);
    assert_eq!(
        (info.width, info.height, info.color_type),
        (w.into(), h.into(), png::ColorType::Rgb)
    );
    assert_png_density(density, 600.);
    let off = raw
        .iter()
        .zip(&pixels)
        .map(|(a, b)| a.abs_diff(*b))
        .max()
        .unwrap();
    assert!(raw.len() == pixels.len() && off <= 8, "{off}");
}

#[test]
fn native_scan_preserves_full_canvas_clip_and_invisible_ocr() {
    let dir = Scratch::new();
    let (w, h) = (83, 117);
    let dpi = 281.8;
    let pixels = gray(w, h, 2);
    let font = b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec();
    let page_w = f64::from(w) * 72.0 / dpi;
    let page_h = f64::from(h) * 72.0 / dpi;
    let clip = format!("q 0 0 {page_w:.12} {page_h:.12} re W n");
    for (name, before, after, objects) in [
        (
            "invisible-text",
            "",
            "BT /F1 10 Tf 3 Tr 1 0 0 1 2 5 Tm (OCR) Tj ET",
            vec![font.clone()],
        ),
        ("full-canvas-clip", clip.as_str(), "Q", vec![]),
    ] {
        let input = save(
            &dir.0,
            &format!("{name}.pdf"),
            &scan_pdf(w, h, 8, 1, dpi, 0, "", before, after, "", &pixels, &objects),
        );
        let out = export(&dir.0, name, &input, "png");
        let (info, density, raw) = png(&out);
        assert_eq!(
            (info.width, info.height, info.color_type, info.bit_depth),
            (w, h, png::ColorType::Grayscale, png::BitDepth::Eight)
        );
        assert_png_density(density, dpi);
        assert_eq!(raw, pixels, "{name}");
    }
}
