//! A scan whose data ends early is worth looking at, so the viewer draws the
//! rows that are there. No job may write such a picture as if it were whole.
#![cfg(not(any(target_family = "wasm", target_os = "android")))]

use evb_engine::{run, Control};
use evb_native_support::job::Host;
use evb_pdf_page_ops::ocr_job::OcrPdfSession;
use evb_pdf_tile::{ImageBudget, SinglePageSlice, TileBackground};
use flate2::{read::ZlibDecoder, write::ZlibEncoder, Compression};
use serde_json::{json, Value};
use std::{
    fs,
    io::{self, Read, Write},
    ops::Range,
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};

/// One page whose only content is a scan, plus the scratch folder of its job.
struct Scan {
    dir: PathBuf,
    data: Vec<u8>,
}

#[derive(Clone, Copy)]
struct Kind {
    side: usize,
    bits: usize,
    colors: usize,
}

/// 75 MB of samples, more than a decoded picture may have unless its size is exact.
const COLOR: Kind = Kind {
    side: 5_000,
    bits: 8,
    colors: 3,
};
/// More pixels than one picture may have, so the reader cuts it into tiles.
const BILEVEL: Kind = Kind {
    side: 8_400,
    bits: 1,
    colors: 1,
};

/// Small pictures in every other codec, which the reader decodes itself.
struct Codec {
    name: &'static str,
    side: usize,
    dict: &'static str,
    data: &'static [u8],
    /// In the page's instructions, where a picture has no object of its own.
    inline: bool,
}

macro_rules! codec {
    ($file:literal, $side:literal, $dict:literal) => {
        Codec {
            name: $file,
            side: $side,
            dict: $dict,
            data: include_bytes!(concat!("fixtures/codecs/", $file)),
            inline: false,
        }
    };
}

const CODECS: [Codec; 9] = [
    codec!(
        "g4.fax",
        256,
        "/ColorSpace/DeviceGray/BitsPerComponent 1/Filter/CCITTFaxDecode/DecodeParms<</K -1/Columns 256>>"
    ),
    codec!(
        "g3-1d.fax",
        256,
        "/ColorSpace/DeviceGray/BitsPerComponent 1/Filter/CCITTFaxDecode/DecodeParms<</K 0/Columns 256>>"
    ),
    codec!(
        "generic.jb2",
        256,
        "/ColorSpace/DeviceGray/BitsPerComponent 1/Filter/JBIG2Decode"
    ),
    codec!(
        "symbols.jb2",
        256,
        "/ColorSpace/DeviceGray/BitsPerComponent 1/Filter/JBIG2Decode/DecodeParms<</JBIG2Globals 6 0 R>>"
    ),
    codec!(
        "base.jpg",
        128,
        "/ColorSpace/DeviceRGB/BitsPerComponent 8/Filter/DCTDecode"
    ),
    codec!(
        "prog.jpg",
        128,
        "/ColorSpace/DeviceRGB/BitsPerComponent 8/Filter/DCTDecode"
    ),
    codec!(
        "one.jp2",
        128,
        "/ColorSpace/DeviceRGB/BitsPerComponent 8/Filter/JPXDecode"
    ),
    codec!(
        "tiles.j2k",
        128,
        "/ColorSpace/DeviceRGB/BitsPerComponent 8/Filter/JPXDecode"
    ),
    Codec {
        name: "inline",
        side: 128,
        dict: "/W 128/H 128/BPC 8/CS/RGB/F[/AHx/DCT]",
        data: include_bytes!("fixtures/codecs/base.jpg"),
        inline: true,
    },
];

const BOTH: [(Kind, &str); 2] = [(COLOR, "color"), (BILEVEL, "bilevel")];

impl Scan {
    fn new(name: &str, kind: Kind, rows: usize) -> Self {
        let Kind { side, bits, colors } = kind;
        let mut data = ZlibEncoder::new(Vec::new(), Compression::fast());
        // Vertical stripes, so that a missing row is white and nothing else is.
        let row: Vec<u8> = (0..(side * bits * colors).div_ceil(8))
            .map(|x| if x / 48 % 2 == 0 { 0x11 } else { 0x66 })
            .collect();
        for _ in 0..rows {
            data.write_all(&row).unwrap();
        }
        let data = data.finish().unwrap();
        let space = if colors == 3 { "RGB" } else { "Gray" };
        let points = side * 72 / 600;
        let dict = format!(
            "/Width {side}/Height {side}/BitsPerComponent {bits}/ColorSpace/Device{space}\
             /Filter/FlateDecode"
        );
        Self::page(name, points, &dict, data, None)
    }

    /// `part` is how much of the picture's data the file has.
    fn codec(job: &str, codec: &Codec, part: f64) -> Self {
        let Codec {
            name,
            side,
            dict,
            data,
            inline,
        } = codec;
        let data = data[..(data.len() as f64 * part) as usize].to_vec();
        let job = format!("{job}-{name}-{part}");
        if *inline {
            let hex: String = data.iter().map(|byte| format!("{byte:02x}")).collect();
            let picture = format!("BI {dict} ID {hex}>\nEI");
            return Self::page(&job, *side, "/Width 1/Height 1", data, Some(&picture));
        }
        let dict = format!("/Width {side}/Height {side}{dict}");
        Self::page(&job, *side, &dict, data, None)
    }

    fn page(name: &str, points: usize, dict: &str, data: Vec<u8>, inline: Option<&str>) -> Self {
        let dir = std::env::temp_dir().join(format!("evb-damaged-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        let picture = inline.unwrap_or("/I Do");
        let content = format!("q {points} 0 0 {points} 0 0 cm {picture} Q");
        let objects = [
            b"<</Type/Catalog/Pages 2 0 R>>".to_vec(),
            b"<</Type/Pages/Kids[3 0 R]/Count 1>>".to_vec(),
            format!(
                "<</Type/Page/Parent 2 0 R/MediaBox[0 0 {points} {points}]/Contents 4 0 R\
                 /Resources<</XObject<</I 5 0 R>>>>>>"
            )
            .into_bytes(),
            stream("", content.as_bytes()),
            stream(&format!("/Type/XObject/Subtype/Image{dict}"), &data),
            stream("", include_bytes!("fixtures/codecs/symbols.globals")),
        ];
        let mut pdf = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (index, object) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            writeln!(pdf, "{} 0 obj", index + 1).unwrap();
            pdf.extend_from_slice(object);
            pdf.extend_from_slice(b"\nendobj\n");
        }
        let start = pdf.len();
        write!(pdf, "xref\n0 7\n0000000000 65535 f \n").unwrap();
        for offset in offsets {
            writeln!(pdf, "{offset:010} 00000 n ").unwrap();
        }
        write!(
            pdf,
            "trailer<</Size 7/Root 1 0 R>>\nstartxref\n{start}\n%%EOF\n"
        )
        .unwrap();
        fs::write(dir.join("scan.pdf"), pdf).unwrap();
        Self { dir, data }
    }

    fn run(&self, job: Value) -> Value {
        let request = json!({
            "inputs": [self.dir.join("scan.pdf")], "scratch": self.dir.join("scratch"), "job": job,
        });
        serde_json::to_value(run(
            &serde_json::to_vec(&request).unwrap(),
            &Control::default(),
            &|_, _| {},
        ))
        .unwrap()
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut object = format!("<<{dict}/Length {}>>stream\n", data.len()).into_bytes();
    object.extend_from_slice(data);
    object.extend_from_slice(b"\nendstream");
    object
}

/// From the renderer, and from Scan Cleanup's own decoder of bilevel scans.
const REFUSALS: [&str; 2] = [
    "A picture on the page lacks a part of its data",
    "image stream is shorter than its size",
];

/// The job succeeds with a whole scan and refuses one that misses its end.
fn refuses_a_partial_scan(name: &str, kinds: &[(Kind, &str)], job: &Value) {
    let mut wrong = Vec::new();
    let mut check = |label: &str, whole: &Scan, cut: &Scan| {
        let event = whole.run(job.clone());
        if event["type"] != "result" {
            wrong.push(format!("{label}, whole: {event}"));
        }
        let event = cut.run(job.clone());
        if event["type"] != "error" || event["code"] != "damaged-image" {
            wrong.push(format!("{label}: {event}"));
        }
        event
    };
    for &(kind, label) in kinds {
        let whole = Scan::new(&format!("{name}-{label}-whole"), kind, kind.side);
        let cut = Scan::new(&format!("{name}-{label}"), kind, kind.side / 10 * 9);
        let event = check(label, &whole, &cut);
        let message = event["message"].as_str().unwrap_or_default();
        // Scan Cleanup names the page too.
        let reason = message.strip_prefix("Page 1: ").unwrap_or(message);
        assert!(REFUSALS.contains(&reason), "{name} {label}: {event}");
    }
    for codec in &CODECS {
        let whole = Scan::codec(name, codec, 1.);
        for part in [0.9, 0.5] {
            check(codec.name, &whole, &Scan::codec(name, codec, part));
        }
    }
    assert!(
        wrong.is_empty(),
        "{name} did not refuse a partial scan: {wrong:#?}"
    );
}

#[test]
fn image_export_refuses_a_partial_scan() {
    refuses_a_partial_scan(
        "export",
        &BOTH,
        &json!({"kind": "image-export", "options": {"source": "pdf", "format": "png"}}),
    );
}

#[test]
fn a_print_raster_refuses_a_partial_scan() {
    refuses_a_partial_scan(
        "print",
        &BOTH,
        &json!({"kind": "image-export", "options": {
            "source": "pdf", "format": "png", "print": true, "desktop": true,
        }}),
    );
}

/// The desktop app prints from tiles, which it also draws on the screen.
#[test]
fn a_print_tile_refuses_a_partial_scan() {
    let tile = |slice: Value| {
        json!({"kind": "pdf-operation", "options": {
            "operation": "renderPageTile", "pages": [1],
            "payload": {
                "width": 60, "height": 60, "opaque": true,
                "matrix": [0.1, 0, 0, -0.1, 0, 60], "slice": slice,
            },
        }})
    };
    refuses_a_partial_scan("tile", &BOTH, &tile(json!({"intent": "print"})));
    let layers = json!({"intent": "none", "layerIntent": "print"});
    refuses_a_partial_scan("tile-layers", &BOTH, &tile(layers));
    for (kind, label) in BOTH {
        let cut = Scan::new(&format!("tile-{label}-shown"), kind, kind.side / 10 * 9);
        let event = cut.run(tile(json!({"intent": "display"})));
        assert_eq!(event["type"], "result", "{label}: {event}");
        assert_eq!(
            event["result"]["report"]["data"]["partial"], true,
            "{event}"
        );
        let whole = Scan::new(&format!("tile-{label}-whole-preview"), kind, kind.side);
        let event = whole.run(tile(json!({"intent": "none"})));
        assert_eq!(event["type"], "result", "{label}: {event}");
        assert!(event["result"]["report"]["data"].is_null(), "{event}");
    }
}

/// The reader sees a few rows at a time. Whatever its decoder can do with that,
/// the picture is the one that is drawn at once.
#[test]
fn a_scan_shown_row_by_row_looks_as_it_does_at_once() {
    const SIDE: usize = 2560;
    for codec in &CODECS {
        let scan = Scan::codec("rows", codec, 1.);
        let show = |parts: &[(usize, usize)]| {
            let scale = SIDE / codec.side;
            let path = scan.dir.join("scan.pdf");
            let mut lines = format!("{}\n", json!({"open": {"path": path, "revision": "1"}}));
            for (index, (top, rows)) in parts.iter().enumerate() {
                let line = json!({"render": {
                    "generation": index + 1, "page": 1, "width": SIDE, "height": rows,
                    "matrix": [scale, 0, 0, -(scale as i64), 0, SIDE - top],
                    "opaque": true, "slice": {"intent": "display"},
                }});
                lines += &format!("{line}\n");
            }
            let mut out = Vec::new();
            evb_engine::view::serve(lines.as_bytes(), &mut out).unwrap();
            let mut rest = out.as_slice();
            let mut pixels = Vec::new();
            while let Some(end) = rest.iter().position(|&byte| byte == b'\n') {
                let header: Value = serde_json::from_slice(&rest[..end]).unwrap();
                assert_ne!(header["type"], "error", "{}: {header}", codec.name);
                let (payload, next) =
                    rest[end + 1..].split_at(header["bytes"].as_u64().unwrap() as usize);
                pixels.extend((header["type"] == "tile").then(|| payload.to_vec()));
                rest = next;
            }
            pixels
        };
        let whole = show(&[(0, SIDE)]).remove(0);
        // In the middle, below it, above both, and away from all of them.
        let parts = [(900, 300), (1200, 500), (500, 450), (2300, 260)];
        for ((top, rows), part) in parts.into_iter().zip(show(&parts)) {
            let same = &whole[top * SIDE * 4..(top + rows) * SIDE * 4];
            assert!(part == same, "{} from row {top}", codec.name);
        }
    }
}

/// The decoder asks again and again whether it shall end, so the number of its
/// questions tells how much it decodes.
#[test]
fn a_picture_shown_row_by_row_is_decoded_once_if_it_is_kept() {
    const DECODED: usize = 128 * 128 * 3;
    let tiles = CODECS.iter().find(|codec| codec.name == "tiles.j2k");
    let scan = Scan::codec("once", tiles.unwrap(), 1.);
    // The questions for the first row of tiles, and those of the other seven
    // that are not asked when they are drawn again.
    let decode = |cache_bytes: usize| {
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        let budget = ImageBudget::new(128 << 20, move || {
            count.fetch_add(1, Ordering::Relaxed);
            false
        });
        let pdf = fs::read(scan.dir.join("scan.pdf")).unwrap();
        let budget = budget.with_cache_bytes(cache_bytes);
        let mut page = SinglePageSlice::open_with_image_budget(pdf, budget).unwrap();
        page.hold_oversized_picture(true);
        let mut draw = |rows: Range<u32>| {
            asked.store(0, Ordering::Relaxed);
            for row in rows {
                let matrix = [4., 0., 0., -4., 0., 512. - f64::from(row) * 64.];
                let tile = page.render_tile(512, 64, TileBackground::OpaqueWhite, matrix);
                tile.unwrap().complete().unwrap();
            }
            asked.load(Ordering::Relaxed)
        };
        let first = draw(0..1);
        let others = draw(1..8);
        (first, others - draw(1..8))
    };
    let (kept_first, kept_others) = decode(DECODED);
    let (large_first, large_others) = decode(DECODED - 1);
    let asked = format!("kept {kept_first} + {kept_others}, large {large_first} + {large_others}");
    assert_eq!(kept_others, 0, "{asked}");
    // One that is too large for that gets only the rows in view.
    assert!(large_first < kept_first && large_others > 0, "{asked}");
}

#[test]
fn scan_cleanup_refuses_a_partial_scan() {
    let settings = json!({
        "layoutMode": "force-single", "outputMode": "color", "preserveOriginalQuality": true,
        "crop": false, "matchPageSize": false, "pageOverrides": {},
    });
    // The bilevel scan never reaches the renderer: its own decoder refuses it.
    let convert = json!({"kind": "scan-convert", "options": {"settings": settings}});
    refuses_a_partial_scan("cleanup", &BOTH, &convert);
    let preview = json!({"kind": "scan-convert", "options": {
        "preview": 1, "previewDpi": 100, "settings": settings,
    }});
    refuses_a_partial_scan("cleanup-preview", &BOTH, &preview);
}

#[test]
fn scan_cleanup_refuses_valid_scan_with_unreadable_content_member_in_grayscale() {
    let dir = std::env::temp_dir().join(format!(
        "evb-damaged-partial-contents-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir).unwrap();
    let side = 600usize;
    let mut compressed = ZlibEncoder::new(Vec::new(), Compression::fast());
    let row = vec![0x88u8; side];
    for _ in 0..side {
        compressed.write_all(&row).unwrap();
    }
    let data = compressed.finish().unwrap();
    let points = 144usize;
    let content = format!("q {points} 0 0 {points} 0 0 cm /I Do Q");
    let objects = [
        b"<</Type/Catalog/Pages 2 0 R>>".to_vec(),
        b"<</Type/Pages/Kids[3 0 R]/Count 1>>".to_vec(),
        format!(
            "<</Type/Page/Parent 2 0 R/MediaBox[0 0 {points} {points}]\
             /Contents[4 0 R 6 0 R]/Resources<</XObject<</I 5 0 R>>>>>>"
        )
        .into_bytes(),
        stream("", content.as_bytes()),
        stream(
            &format!(
                "/Type/XObject/Subtype/Image/Width {side}/Height {side}\
                 /BitsPerComponent 8/ColorSpace/DeviceGray/Filter/FlateDecode"
            ),
            &data,
        ),
        // Cyclic second /Contents member: display slicing drops it and marks EVBPartial.
        b"[6 0 R]".to_vec(),
    ];
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        writeln!(pdf, "{} 0 obj", index + 1).unwrap();
        pdf.extend_from_slice(object);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let start = pdf.len();
    write!(pdf, "xref\n0 7\n0000000000 65535 f \n").unwrap();
    for offset in offsets {
        writeln!(pdf, "{offset:010} 00000 n ").unwrap();
    }
    write!(
        pdf,
        "trailer<</Size 7/Root 1 0 R>>\nstartxref\n{start}\n%%EOF\n"
    )
    .unwrap();
    fs::write(dir.join("scan.pdf"), pdf).unwrap();
    let scan = Scan { dir, data };

    let settings = json!({
        "layoutMode": "force-single",
        "outputMode": "grayscale",
        "preserveOriginalQuality": true,
        "crop": false,
        "matchPageSize": false,
        "pageOverrides": {},
    });
    let convert = scan.run(json!({"kind": "scan-convert", "options": {"settings": settings}}));
    assert_eq!(
        convert["type"], "error",
        "grayscale scan-convert must refuse a valid scan with an unreadable /Contents member: {convert}"
    );
    let preview = scan.run(json!({"kind": "scan-convert", "options": {
        "preview": 1, "previewDpi": 150, "settings": settings,
    }}));
    assert_eq!(
        preview["type"], "error",
        "grayscale scan-convert preview must refuse a valid scan with an unreadable /Contents member: {preview}"
    );
}

#[test]
fn optimize_keeps_the_original_of_a_partial_scan() {
    let optimize = json!({"kind": "optimize", "options": {"preset": "blackAndWhite"}});
    for (kind, label) in BOTH {
        let whole = Scan::new(&format!("optimize-{label}-whole"), kind, kind.side);
        let event = whole.run(optimize.clone());
        let replaced = "/result/report/diagnostics/replacedPages";
        assert_eq!(event.pointer(replaced), Some(&json!(1)), "{label}: {event}");
        let cut = Scan::new(&format!("optimize-{label}"), kind, kind.side / 10 * 9);
        let event = cut.run(optimize.clone());
        assert_eq!(event.pointer(replaced), Some(&json!(0)), "{label}: {event}");
        let Some(output) = event["result"]["output"].as_str() else {
            // No stream got smaller, so there is no new file.
            continue;
        };
        let pdf = fs::read(cut.dir.join("scratch").join(output)).unwrap();
        assert!(
            inflated_streams(&pdf).contains(&inflated(&cut.data).unwrap()),
            "{label}: the samples of the scan changed"
        );
    }
    for codec in &CODECS {
        let cut = Scan::codec("optimize", codec, 0.5);
        let event = cut.run(optimize.clone());
        assert_eq!(
            event.pointer("/result/report/diagnostics/replacedPages"),
            Some(&json!(0)),
            "{}: {event}",
            codec.name
        );
    }
}

fn inflated(data: &[u8]) -> Option<Vec<u8>> {
    let mut samples = Vec::new();
    ZlibDecoder::new(data).read_to_end(&mut samples).ok()?;
    Some(samples)
}

fn inflated_streams(pdf: &[u8]) -> Vec<Vec<u8>> {
    let mark = b"stream\n";
    (0..pdf.len())
        .filter(|&at| pdf[at..].starts_with(mark))
        .filter_map(|at| inflated(&pdf[at + mark.len()..]))
        .collect()
}

struct Pdf(Vec<u8>);

impl Host for Pdf {
    fn input_len(&self, _: usize) -> io::Result<u64> {
        Ok(self.0.len() as u64)
    }

    fn read_at(&self, _: usize, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        let start = offset as usize;
        let part = self.0.get(start..start + buffer.len());
        buffer.copy_from_slice(part.ok_or(io::ErrorKind::UnexpectedEof)?);
        Ok(())
    }

    fn create(&self, _: &str) -> io::Result<Box<dyn Write + '_>> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn scratch(&self, _: &str) -> io::Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn rename(&self, _: &str, _: &str) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn remove(&self, _: &str) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn progress(&self, _: u32, _: u32) -> io::Result<()> {
        Ok(())
    }

    fn workers(&self) -> usize {
        1
    }
}

fn ocr_reads(scan: &Scan) -> bool {
    let host = Pdf(fs::read(scan.dir.join("scan.pdf")).unwrap());
    let mut session = OcrPdfSession::open(&host).unwrap();
    session
        .prepare_page_raster(1, 100.)
        .and_then(|page| page.into_rgb())
        .is_ok()
}

#[test]
fn ocr_refuses_a_partial_scan() {
    for (kind, label) in BOTH {
        for rows in [kind.side, kind.side / 10 * 9] {
            let scan = Scan::new(&format!("ocr-{label}-{rows}"), kind, rows);
            assert_eq!(ocr_reads(&scan), rows == kind.side, "{label}, {rows} rows");
        }
    }
    for codec in &CODECS {
        for part in [1., 0.9, 0.5] {
            let scan = Scan::codec("ocr", codec, part);
            assert_eq!(ocr_reads(&scan), part == 1., "{}: {part}", codec.name);
        }
    }
}

fn single_page_pdf(objects: [Vec<u8>; 5]) -> Vec<u8> {
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        writeln!(pdf, "{} 0 obj", index + 1).unwrap();
        pdf.extend_from_slice(object);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let start = pdf.len();
    write!(pdf, "xref\n0 6\n0000000000 65535 f \n").unwrap();
    for offset in offsets {
        writeln!(pdf, "{offset:010} 00000 n ").unwrap();
    }
    write!(
        pdf,
        "trailer<</Size 6/Root 1 0 R>>\nstartxref\n{start}\n%%EOF\n"
    )
    .unwrap();
    pdf
}

fn tile(scan: &Scan, intent: &str) -> Value {
    scan.run(json!({"kind": "pdf-operation", "options": {
        "operation": "renderPageTile", "pages": [1],
        "payload": {
            "width": 60, "height": 60, "opaque": true,
            "matrix": [0.1, 0, 0, -0.1, 0, 60], "slice": {"intent": intent},
        },
    }}))
}

fn compressed_gray_square() -> (usize, Vec<u8>) {
    let side = 64usize;
    let mut compressed = ZlibEncoder::new(Vec::new(), Compression::fast());
    let row = vec![0x66u8; side];
    for _ in 0..side {
        compressed.write_all(&row).unwrap();
    }
    let data = compressed.finish().unwrap();
    (side, data)
}

#[test]
fn display_only_endobj_recovery_draws_on_screen_and_is_refused_by_export_print_ocr_and_scan_cleanup(
) {
    let dir = std::env::temp_dir().join(format!(
        "evb-damaged-unverified-extent-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir).unwrap();
    let (side, data) = compressed_gray_square();
    let points = 144usize;
    let content = format!("q {points} 0 0 {points} 0 0 cm /I Do Q");
    // /Contents stream has wrong /Length and NO `endstream` (ends directly at `endobj`):
    // Display recovers its extent and marks `/EVBPartial true`.
    let objects = [
        b"<</Type/Catalog/Pages 2 0 R>>".to_vec(),
        b"<</Type/Pages/Kids[3 0 R]/Count 1>>".to_vec(),
        format!(
            "<</Type/Page/Parent 2 0 R/MediaBox[0 0 {points} {points}]\
             /Contents 4 0 R/Resources<</XObject<</I 5 0 R>>>>>>"
        )
        .into_bytes(),
        format!("<</Length 99999>>\nstream\n{content}").into_bytes(),
        stream(
            &format!(
                "/Type/XObject/Subtype/Image/Width {side}/Height {side}\
                 /BitsPerComponent 8/ColorSpace/DeviceGray/Filter/FlateDecode"
            ),
            &data,
        ),
    ];
    let pdf = single_page_pdf(objects);
    fs::write(dir.join("scan.pdf"), pdf).unwrap();
    let scan = Scan { dir, data };

    // 1. Screen display draws the surviving page and flags partial: true.
    let display = tile(&scan, "display");
    assert_eq!(display["type"], "result", "display must draw: {display}");
    assert_eq!(
        display["result"]["report"]["data"]["partial"], true,
        "display tile must carry partial=true: {display}"
    );

    // 2. Image export refuses it.
    let export =
        scan.run(json!({"kind": "image-export", "options": {"source": "pdf", "format": "png"}}));
    assert_eq!(
        export["type"], "error",
        "image export must refuse Display-only sole-endobj recovery: {export}"
    );

    // 3. Print (both print raster export and print tile) refuses it.
    let print_raster = scan.run(json!({"kind": "image-export", "options": {
        "source": "pdf", "format": "png", "print": true, "desktop": true,
    }}));
    assert_eq!(
        print_raster["type"], "error",
        "print raster must refuse Display-only sole-endobj recovery: {print_raster}"
    );
    let print_tile = tile(&scan, "print");
    assert_eq!(
        print_tile["type"], "error",
        "print tile must refuse Display-only sole-endobj recovery: {print_tile}"
    );

    // 4. OCR refuses it.
    assert!(
        !ocr_reads(&scan),
        "OCR must refuse Display-only sole-endobj recovery"
    );

    // 5. Scan Cleanup refuses it.
    let settings = json!({
        "layoutMode": "force-single", "outputMode": "grayscale", "preserveOriginalQuality": true,
        "crop": false, "matchPageSize": false, "pageOverrides": {},
    });
    let convert = scan.run(json!({"kind": "scan-convert", "options": {"settings": settings}}));
    assert_eq!(
        convert["type"], "error",
        "Scan Cleanup must refuse Display-only sole-endobj recovery: {convert}"
    );

    // 6. Sparse Paint (readPageDisplayList) refuses sole-endobj /Contents.
    let paint = scan.run(json!({"kind": "pdf-operation", "options": {
        "operation": "readPageDisplayList", "pages": [1],
    }}));
    assert_eq!(
        paint["type"], "error",
        "readPageDisplayList (PageRead::Paint) must refuse Display-only sole-endobj recovery: {paint}"
    );

    // 7. Sparse Image (decodePageImageFile) refuses sole-endobj image stream.
    let img_dir = std::env::temp_dir().join(format!(
        "evb-damaged-unverified-image-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&img_dir);
    fs::create_dir(&img_dir).unwrap();
    let mut bad_img = format!(
        "<</Type/XObject/Subtype/Image/Width {side}/Height {side}\
         /BitsPerComponent 8/ColorSpace/DeviceGray/Filter/FlateDecode/Length 99999>>\nstream\n"
    )
    .into_bytes();
    bad_img.extend_from_slice(&scan.data);
    let img_objects = [
        b"<</Type/Catalog/Pages 2 0 R>>".to_vec(),
        b"<</Type/Pages/Kids[3 0 R]/Count 1>>".to_vec(),
        format!(
            "<</Type/Page/Parent 2 0 R/MediaBox[0 0 {points} {points}]\
             /Contents 4 0 R/Resources<</XObject<</I 5 0 R>>>>>>"
        )
        .into_bytes(),
        stream("", content.as_bytes()),
        bad_img,
    ];
    let mut img_pdf = b"%PDF-1.7\n".to_vec();
    let mut img_offsets = Vec::new();
    for (index, object) in img_objects.iter().enumerate() {
        img_offsets.push(img_pdf.len());
        writeln!(img_pdf, "{} 0 obj", index + 1).unwrap();
        img_pdf.extend_from_slice(object);
        img_pdf.extend_from_slice(b"\nendobj\n");
    }
    let img_start = img_pdf.len();
    write!(img_pdf, "xref\n0 6\n0000000000 65535 f \n").unwrap();
    for offset in img_offsets {
        writeln!(img_pdf, "{offset:010} 00000 n ").unwrap();
    }
    write!(
        img_pdf,
        "trailer<</Size 6/Root 1 0 R>>\nstartxref\n{img_start}\n%%EOF\n"
    )
    .unwrap();
    fs::write(img_dir.join("scan.pdf"), img_pdf).unwrap();
    let img_scan = Scan {
        dir: img_dir,
        data: scan.data.clone(),
    };
    let decode_img = img_scan.run(json!({"kind": "pdf-operation", "options": {
        "operation": "decodePageImageFile",
        "payload": {"pageNumber": 1, "resource": "I"},
    }}));
    assert_eq!(
        decode_img["type"], "error",
        "decodePageImageFile (PageRead::Image) must refuse Display-only sole-endobj image stream: {decode_img}"
    );
}

#[test]
fn complete_user_pdf_with_foreign_evb_partial_exports_prints_ocrs_and_scans_normally() {
    let dir =
        std::env::temp_dir().join(format!("evb-foreign-partial-marker-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir).unwrap();
    let (side, data) = compressed_gray_square();
    let points = 144usize;
    let content = format!("q {points} 0 0 {points} 0 0 cm /I Do Q");
    let objects = [
        b"<</Type/Catalog/Pages 2 0 R>>".to_vec(),
        b"<</Type/Pages/Kids[3 0 R]/Count 1>>".to_vec(),
        format!(
            "<</Type/Page/Parent 2 0 R/MediaBox[0 0 {points} {points}]\
             /EVBPartial true/Contents 4 0 R/Resources<</XObject<</I 5 0 R>>>>>>"
        )
        .into_bytes(),
        stream("", content.as_bytes()),
        stream(
            &format!(
                "/Type/XObject/Subtype/Image/Width {side}/Height {side}\
                 /BitsPerComponent 8/ColorSpace/DeviceGray/Filter/FlateDecode"
            ),
            &data,
        ),
    ];
    let pdf = single_page_pdf(objects);
    fs::write(dir.join("scan.pdf"), &pdf).unwrap();
    let scan = Scan { dir, data };

    // 1. Display tile draws with partial=false.
    let display = tile(&scan, "display");
    assert_eq!(display["type"], "result", "display must draw: {display}");
    assert_ne!(
        display["result"]["report"]["data"]["partial"], true,
        "foreign /EVBPartial must not mark display tile partial: {display}"
    );

    // 2. Image export succeeds.
    let export =
        scan.run(json!({"kind": "image-export", "options": {"source": "pdf", "format": "png"}}));
    assert_eq!(
        export["type"], "result",
        "image export must ignore foreign /EVBPartial: {export}"
    );

    // 3. Print (raster + tile) succeeds.
    let print_raster = scan.run(json!({"kind": "image-export", "options": {
        "source": "pdf", "format": "png", "print": true, "desktop": true,
    }}));
    assert_eq!(
        print_raster["type"], "result",
        "print raster must ignore foreign /EVBPartial: {print_raster}"
    );
    let print_tile = tile(&scan, "print");
    assert_eq!(
        print_tile["type"], "result",
        "print tile must ignore foreign /EVBPartial: {print_tile}"
    );

    // 4. Scan Cleanup succeeds.
    let settings = json!({
        "layoutMode": "force-single", "outputMode": "grayscale", "preserveOriginalQuality": true,
        "crop": false, "matchPageSize": false, "pageOverrides": {},
    });
    let convert = scan.run(json!({"kind": "scan-convert", "options": {"settings": settings}}));
    assert_eq!(
        convert["type"], "result",
        "Scan Cleanup must ignore foreign /EVBPartial: {convert}"
    );

    // 6. Direct sparse image output succeeds.
    let decode_img = scan.run(json!({"kind": "pdf-operation", "options": {
        "operation": "decodePageImageFile",
        "payload": {"pageNumber": 1, "resource": "I"},
    }}));
    assert_eq!(
        decode_img["type"], "result",
        "decodePageImageFile must ignore foreign /EVBPartial: {decode_img}"
    );
    assert_eq!(
        decode_img["result"]["report"]["data"]["status"], "decoded",
        "decodePageImageFile must decode complete foreign-marker image: {decode_img}"
    );
}

#[test]
fn warmed_session_outputs_refuse_unverified_objstm_ancestors() {
    let dir =
        std::env::temp_dir().join(format!("evb-warmed-session-objstm-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir).unwrap();
    let (side, data) = compressed_gray_square();
    let points = 144usize;
    let content = format!("q {points} 0 0 {points} 0 0 cm /I Do Q");

    // Put /Catalog (1) and /Pages (2) in /ObjStm (6) with wrong /Length and no `endstream`
    // (ends directly at `endobj`), while /Page (3), /Contents (4), and /Image (5) are valid.
    let catalog = b"<< /Type /Catalog /Pages 2 0 R >>";
    let pages =
        format!("<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 {points} {points}] >>");
    let objstm_header = format!("1 0 2 {} ", catalog.len() + 1);
    let first = objstm_header.len();
    let mut objstm_body = objstm_header.into_bytes();
    objstm_body.extend_from_slice(catalog);
    objstm_body.push(b'\n');
    objstm_body.extend_from_slice(pages.as_bytes());

    let mut pdf = b"%PDF-1.5\n".to_vec();
    let mut offsets = [0usize; 8];
    offsets[3] = pdf.len();
    pdf.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /XObject << /I 5 0 R >> >> >>\nendobj\n",
    );
    offsets[4] = pdf.len();
    pdf.extend_from_slice(b"4 0 obj\n");
    pdf.extend_from_slice(&stream("", content.as_bytes()));
    pdf.extend_from_slice(b"\nendobj\n");
    offsets[5] = pdf.len();
    pdf.extend_from_slice(b"5 0 obj\n");
    pdf.extend_from_slice(&stream(
        &format!(
            "/Type/XObject/Subtype/Image/Width {side}/Height {side}\
             /BitsPerComponent 8/ColorSpace/DeviceGray/Filter/FlateDecode"
        ),
        &data,
    ));
    pdf.extend_from_slice(b"\nendobj\n");
    offsets[6] = pdf.len();
    pdf.extend_from_slice(
        format!("6 0 obj\n<< /Type /ObjStm /N 2 /First {first} /Length 99999 >>\nstream\n")
            .as_bytes(),
    );
    pdf.extend_from_slice(&objstm_body);
    pdf.extend_from_slice(b"\nendobj\n");
    offsets[7] = pdf.len();
    let mut xref_data = Vec::new();
    let push_entry = |buf: &mut Vec<u8>, ty: u8, f2: u32, f3: u8| {
        buf.push(ty);
        buf.extend_from_slice(&f2.to_be_bytes());
        buf.push(f3);
    };
    push_entry(&mut xref_data, 0, 0, 255);
    push_entry(&mut xref_data, 2, 6, 0);
    push_entry(&mut xref_data, 2, 6, 1);
    push_entry(&mut xref_data, 1, offsets[3] as u32, 0);
    push_entry(&mut xref_data, 1, offsets[4] as u32, 0);
    push_entry(&mut xref_data, 1, offsets[5] as u32, 0);
    push_entry(&mut xref_data, 1, offsets[6] as u32, 0);
    push_entry(&mut xref_data, 1, offsets[7] as u32, 0);
    pdf.extend_from_slice(
        format!(
            "7 0 obj\n<< /Type /XRef /Size 8 /W [1 4 1] /Root 1 0 R /Length {} >>\nstream\n",
            xref_data.len()
        )
        .as_bytes(),
    );
    pdf.extend_from_slice(&xref_data);
    pdf.extend_from_slice(
        format!("\nendstream\nendobj\nstartxref\n{}\n%%EOF\n", offsets[7]).as_bytes(),
    );
    fs::write(dir.join("scan.pdf"), &pdf).unwrap();
    let scan = Scan { dir, data };

    // 1. Display tile draws and flags partial: true.
    let display = tile(&scan, "display");
    assert_eq!(display["type"], "result", "display must draw: {display}");
    assert_eq!(
        display["result"]["report"]["data"]["partial"], true,
        "display tile must carry partial=true: {display}"
    );

    // 2. Image export warms a persistent session with Geometry before slicing; must refuse.
    let export =
        scan.run(json!({"kind": "image-export", "options": {"source": "pdf", "format": "png"}}));
    assert_eq!(
        export["type"], "error",
        "warmed-session image export must refuse unverified /ObjStm ancestor: {export}"
    );

    // 3. Print (raster via persistent session + print tile) must refuse.
    let print_raster = scan.run(json!({"kind": "image-export", "options": {
        "source": "pdf", "format": "png", "print": true, "desktop": true,
    }}));
    assert_eq!(
        print_raster["type"], "error",
        "warmed-session print raster must refuse unverified /ObjStm ancestor: {print_raster}"
    );
    let print_tile = tile(&scan, "print");
    assert_eq!(
        print_tile["type"], "error",
        "print tile must refuse unverified /ObjStm ancestor: {print_tile}"
    );

    // 4. OCR (persistent session) must refuse.
    assert!(
        !ocr_reads(&scan),
        "warmed-session OCR must refuse unverified /ObjStm ancestor"
    );

    // 5. Scan Cleanup (persistent session) must refuse.
    let settings = json!({
        "layoutMode": "force-single", "outputMode": "grayscale", "preserveOriginalQuality": true,
        "crop": false, "matchPageSize": false, "pageOverrides": {},
    });
    let convert = scan.run(json!({"kind": "scan-convert", "options": {"settings": settings}}));
    assert_eq!(
        convert["type"], "error",
        "warmed-session Scan Cleanup must refuse unverified /ObjStm ancestor: {convert}"
    );

    // 6. Direct sparse image output must refuse.
    let decode_img = scan.run(json!({"kind": "pdf-operation", "options": {
        "operation": "decodePageImageFile",
        "payload": {"pageNumber": 1, "resource": "I"},
    }}));
    assert_eq!(
        decode_img["type"], "error",
        "decodePageImageFile must refuse unverified /ObjStm ancestor: {decode_img}"
    );
}

#[test]
fn a_large_progressive_scan_can_be_previewed_and_printed() {
    let mut bytes = Vec::new();
    let mut encoder = jpeg_encoder::Encoder::new(&mut bytes, 75);
    encoder.set_progressive(true);
    encoder
        .encode(
            &vec![42; 8100 * 8000],
            8100,
            8000,
            jpeg_encoder::ColorType::Luma,
        )
        .unwrap();
    let scan = Scan::page(
        "progressive",
        72,
        "/Width 8100/Height 8000/BitsPerComponent 8/ColorSpace/DeviceGray/Filter/DCTDecode",
        bytes,
        None,
    );
    for job in [
        json!({"kind":"pdf-operation","options":{"operation":"renderPageTile","pages":[1],
            "payload":{"width":72,"height":72,"matrix":[1,0,0,-1,0,72],"opaque":true,"slice":{"intent":"none"}}}}),
        json!({"kind":"image-export","options":{"source":"pdf","format":"png","desktop":true,"print":true}}),
    ] {
        let event = scan.run(job);
        assert_eq!(event["type"], "result", "{event}");
    }
}
