use super::*;
use serde_json::{json, Value};
use std::io;

fn golden() -> Value {
    serde_json::from_str(include_str!(
        "../../../protocol-fixtures/pdf-optimization.json"
    ))
    .unwrap()
}

#[test]
fn typescript_policy() {
    let cases = golden();
    for row in cases["settings"].as_array().unwrap() {
        let options: OptimizeOptions = serde_json::from_value(row[0].clone()).unwrap();
        assert_eq!(
            options.resolve(),
            serde_json::from_value::<Settings>(row[1].clone()).unwrap()
        );
    }
    for row in cases["dpi"].as_array().unwrap() {
        let args = &row[0];
        let options: OptimizeOptions = serde_json::from_value(
            json!({"preset":"custom","settings":{"maxDpi":args[0],"imageScale":args[2]}}),
        )
        .unwrap();
        assert_eq!(
            json!(options.resolve().dpi(args[1].as_f64(), false)),
            row[1]
        );
    }
    for row in cases["render"].as_array().unwrap() {
        let options: OptimizeOptions = serde_json::from_value(row["options"].clone()).unwrap();
        assert_eq!(
            json!(options.resolve().dpi(
                row["sourceDpi"].as_f64(),
                row["directRecompressEligible"] == true
            )),
            row["dpi"]
        );
    }
    for row in cases["suggestion"].as_array().unwrap() {
        let (bytes, pages, images, scans, expected): (
            BytesBreakdown,
            u32,
            u32,
            u32,
            OptimizePreset,
        ) = serde_json::from_value(row.clone()).unwrap();
        assert_eq!(bytes.recommend(pages, images, scans), expected);
    }
    for row in cases["refusals"].as_array().unwrap() {
        let p = &row["profile"];
        assert_eq!(
            json!(refusal(
                p["isSigned"] == true,
                p["isEncrypted"] == true,
                p["pdfaLevel"].as_str(),
                p["hasXfa"] == true,
                row["allowRemovePdfa"] == true
            )),
            row["reason"]
        );
    }
}

struct Fixture {
    bytes: Vec<u8>,
    root: PathBuf,
}
impl Host for Fixture {
    fn input_len(&self, _: usize) -> io::Result<u64> {
        Ok(self.bytes.len() as u64)
    }
    fn read_at(&self, _: usize, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        self.bytes.as_slice().read_at(offset, buffer)
    }
    fn create(&self, name: &str) -> io::Result<Box<dyn Write + '_>> {
        Ok(Box::new(File::create(self.root.join(name))?))
    }
    fn scratch(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        let file = self.root.join(name);
        file.exists().then(|| fs::read(file)).transpose()
    }
    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        fs::rename(self.root.join(from), self.root.join(to))
    }
    fn remove(&self, name: &str) -> io::Result<()> {
        fs::remove_file(self.root.join(name))
    }
    fn progress(&self, _: u32, _: u32) -> io::Result<()> {
        Ok(())
    }
    fn workers(&self) -> usize {
        1
    }
}

#[test]
fn one_worker_runs_both_bilevel_codecs_on_the_job_thread() -> Result<()> {
    let root = std::env::temp_dir().join(format!("optimize-one-worker-{}", std::process::id()));
    fs::create_dir(&root)?;
    let host = Fixture {
        bytes: include_bytes!("../../../../tests/fixtures/optimize-searchable-ccitt.pdf").to_vec(),
        root: root.clone(),
    };
    let options = serde_json::from_value(json!({"preset":"lossless"}))?;
    let before = crate::lossless_images::CODEC_CALLS.get();
    let report = optimize(&host, &options);
    let calls = crate::lossless_images::CODEC_CALLS.get() - before;
    fs::remove_dir_all(root)?;
    let report = report?;
    assert_eq!(report.outcome, OptimizeOutcome::Ready);
    assert_eq!(report.diagnostics.lossless_bilevel_reencoded, 3);
    assert_eq!(
        calls, 6,
        "each picture tries both encoders on its one worker"
    );
    Ok(())
}

#[test]
fn comparison_to_original_keeps_valid_output_larger_than_repaired_input() -> Result<()> {
    let root = std::env::temp_dir().join(format!("optimize-comparison-{}", std::process::id()));
    fs::create_dir(&root)?;
    let options = serde_json::from_value(json!({"preset":"lossless"}))?;
    let original =
        include_bytes!("../../../../tests/fixtures/optimize-searchable-ccitt.pdf").to_vec();
    let first = Fixture {
        bytes: original.clone(),
        root: root.clone(),
    };
    let initial = optimize(&first, &options)?;
    assert_eq!(initial.outcome, OptimizeOutcome::Ready);
    let repaired = first.scratch("output")?.unwrap();
    first.remove("output")?;
    let host = Fixture {
        bytes: repaired,
        root: root.clone(),
    };
    let ordinary = optimize(&host, &options)?;
    assert_eq!(
        ordinary.outcome,
        OptimizeOutcome::NotSmaller,
        "{ordinary:?}"
    );
    assert!(ordinary.optimized_bytes < original.len() as u64);
    let compared =
        serde_json::from_value(json!({"preset":"lossless","comparisonBytes":original.len()}))?;
    let result = optimize(&host, &compared)?;
    assert_eq!(result.outcome, OptimizeOutcome::Ready);
    assert_eq!(result.optimized_bytes, ordinary.optimized_bytes);
    let output = host.scratch("output")?.unwrap();
    assert_eq!(output.len() as u64, result.optimized_bytes);
    assert_eq!(result.page_count, initial.page_count);
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn optimize_fixtures() -> Result<()> {
    let root = std::env::temp_dir().join(format!("optimize-{}", std::process::id()));
    for row in golden()["fixtures"].as_array().unwrap() {
        let name = row[0].as_str().unwrap();
        let expected = &row[1];
        let bytes = fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures")
                .join(name),
        )?;
        fs::create_dir(&root)?;
        let host = Fixture {
            bytes,
            root: root.clone(),
        };
        let options = serde_json::from_value(json!({"preset":expected["preset"]}))?;
        let result = optimize(&host, &options);
        let output = host.scratch("output")?;
        fs::remove_dir_all(&root)?;
        let report = result?;
        assert_eq!(report.outcome, OptimizeOutcome::Ready, "{report:?}");
        assert_eq!(json!(report.diagnostics), expected["diagnostics"]);
        assert_eq!(report.page_count, expected["pageCount"]);
        assert_eq!(report.optimized_pages, expected["optimizedPages"]);
        assert_eq!(output.unwrap().len() as u64, report.optimized_bytes);
        assert!(
            report.optimized_bytes <= expected["optimizedBytes"].as_u64().unwrap(),
            "{name} {report:?}"
        );
    }
    Ok(())
}

#[test]
fn parallel_raster_replace_matches_sequential_bytes_and_keeps_progress_monotonic() -> Result<()> {
    struct CountingHost {
        bytes: Vec<u8>,
        root: PathBuf,
        workers: usize,
        progress_log: std::cell::RefCell<Vec<u32>>,
    }
    impl Host for CountingHost {
        fn input_len(&self, _: usize) -> io::Result<u64> {
            Ok(self.bytes.len() as u64)
        }
        fn read_at(&self, _: usize, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
            self.bytes.as_slice().read_at(offset, buffer)
        }
        fn create(&self, name: &str) -> io::Result<Box<dyn Write + '_>> {
            Ok(Box::new(File::create(self.root.join(name))?))
        }
        fn scratch(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
            let file = self.root.join(name);
            file.exists().then(|| fs::read(file)).transpose()
        }

        fn read_scratch_at(&self, name: &str, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
            let mut file = File::open(self.root.join(name))?;
            file.seek(SeekFrom::Start(offset))?;
            file.read_exact(buffer)
        }
        fn rename(&self, from: &str, to: &str) -> io::Result<()> {
            fs::rename(self.root.join(from), self.root.join(to))
        }
        fn remove(&self, name: &str) -> io::Result<()> {
            fs::remove_file(self.root.join(name))
        }
        fn progress(&self, completed: u32, _: u32) -> io::Result<()> {
            self.progress_log.borrow_mut().push(completed);
            Ok(())
        }
        fn workers(&self) -> usize {
            self.workers
        }
    }

    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let mut kids = Vec::new();
    for p in 0..4u32 {
        let mut rgb = vec![0u8; 400 * 500 * 3];
        for (idx, px) in rgb.chunks_exact_mut(3).enumerate() {
            let x = (idx % 400) as u32;
            let y = (idx / 400) as u32;
            let ink = if (y % 20) < 8 && ((x + p * 7) % 15) < 5 {
                160
            } else {
                0
            };
            px[0] = 230u8.saturating_sub(ink);
            px[1] = 225u8.saturating_sub(ink / 2);
            px[2] = 220u8.saturating_sub(ink);
        }
        let mut jpeg = Vec::new();
        jpeg_encoder::Encoder::new(&mut jpeg, 95)
            .encode(&rgb, 400, 500, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        let mut img = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 400,
                "Height" => 500,
                "BitsPerComponent" => 8,
                "ColorSpace" => "DeviceRGB",
                "Filter" => "DCTDecode",
            },
            jpeg,
        );
        img.allows_compression = false;
        let img_id = doc.add_object(img);
        let content_id = doc.add_object(Stream::new(
            Dictionary::new(),
            b"q 96 0 0 120 0 0 cm /Im0 Do Q\n".to_vec(),
        ));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 96.into(), 120.into()],
            "Resources" => dictionary! { "XObject" => dictionary! { "Im0" => img_id } },
            "Contents" => content_id,
        });
        kids.push(Object::Reference(page_id));
    }
    doc.set_object(
        pages_id,
        dictionary! { "Type" => "Pages", "Count" => 4, "Kids" => kids },
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    let mut input = Vec::new();
    doc.save_to(&mut input)?;

    let options = OptimizeOptions {
        preset: OptimizePreset::BalancedScanned,
        settings: Some(OptimizeOverrides {
            max_dpi: Some(Some(150.0)),
            jpeg_quality: Some(72.0),
            ..Default::default()
        }),
        remove_pdfa: None,
        comparison_bytes: None,
    };

    let mut outputs = Vec::new();
    for workers in [1usize, 4usize] {
        let root =
            std::env::temp_dir().join(format!("optimize-par-{}-{workers}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir(&root)?;
        let host = CountingHost {
            bytes: input.clone(),
            root: root.clone(),
            workers,
            progress_log: std::cell::RefCell::new(Vec::new()),
        };
        let report = optimize(&host, &options)?;
        let bytes = host.scratch("output")?.expect("optimized output written");
        let log = host.progress_log.into_inner();
        fs::remove_dir_all(&root)?;
        assert_eq!(report.outcome, OptimizeOutcome::Ready);
        assert!(
            log.windows(2).all(|w| w[0] <= w[1]),
            "progress went backwards with workers={workers}: {log:?}"
        );
        outputs.push((report, bytes));
    }

    assert_eq!(
        json!(outputs[0].0.diagnostics),
        json!(outputs[1].0.diagnostics)
    );
    assert_pdf_eq(&outputs[0].1, &outputs[1].1);
    Ok(())
}

#[test]
fn custom_color_respects_the_selected_scope() -> Result<()> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let root = std::env::temp_dir().join(format!("optimize-colors-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&root)?;
    for (scope, color, scan, expected_bits) in [
        ("embeddedImagesOnly", "blackAndWhite", false, None),
        ("embeddedImagesOnly", "grayscale", false, Some(8)),
        ("all", "grayscale", false, Some(8)),
        ("all", "blackAndWhite", true, Some(1)),
    ] {
        let name = if scan {
            "optimize-searchable-ccitt.pdf"
        } else {
            "optimize-typeset-photo.pdf"
        };
        let host = Fixture {
            bytes: fs::read(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../tests/fixtures")
                    .join(name),
            )?,
            root: root.clone(),
        };
        let options = serde_json::from_value(json!({
            "preset": "custom",
            "settings": {"mode":"lossy", "scope":scope, "colorMode":color, "maxDpi":150}
        }))?;
        let result = optimize(&host, &options);
        if let Some(bits) = expected_bits {
            assert_eq!(result?.outcome, OptimizeOutcome::Ready);
            let file = root.join("output");
            let pdf = Document::load(&file)?;
            let images: Vec<_> = pdf
                .objects
                .values()
                .filter_map(|obj| obj.as_stream().ok().map(|s| &s.dict))
                .filter(|dict| {
                    dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Image")
                })
                .collect();
            assert!(!images.is_empty());
            for image in images {
                assert_eq!(image.get(b"BitsPerComponent")?.as_i64()?, bits);
                assert_eq!(image.get(b"ColorSpace")?.as_name()?, b"DeviceGray");
            }
            let mark = if scan {
                "Synthetic searchable scan page 1"
            } else {
                "A typeset book"
            };
            assert!(pdf.extract_text(&[1])?.contains(mark));
            fs::remove_file(file)?;
        } else {
            assert!(
                result.is_err(),
                "embedded-only bilevel must not publish 8-bit grayscale: {result:?}"
            );
            let error = result.unwrap_err();
            assert_eq!(
                error.downcast_ref::<NativeError>().map(|err| err.code),
                Some(NativeErrorCode::InvalidRequest)
            );
            assert!(host.scratch("output")?.is_none());
        }
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
struct VirtualOversizeHost {
    input: crate::padded_pdf::PaddedPdf,
    root: PathBuf,
}

#[cfg(not(target_family = "wasm"))]
impl Host for VirtualOversizeHost {
    fn input_len(&self, _: usize) -> io::Result<u64> {
        Ok(self.input.total_len())
    }

    fn read_at(&self, _: usize, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        self.input.read_at(offset, buffer)
    }

    fn create(&self, name: &str) -> io::Result<Box<dyn Write + '_>> {
        Ok(Box::new(File::create(self.root.join(name))?))
    }

    fn scratch(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        let file = self.root.join(name);
        file.exists().then(|| fs::read(file)).transpose()
    }

    fn read_scratch_at(&self, name: &str, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        let mut file = File::open(self.root.join(name))?;
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(buffer)
    }

    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        fs::rename(self.root.join(from), self.root.join(to))
    }

    fn remove(&self, name: &str) -> io::Result<()> {
        fs::remove_file(self.root.join(name))
    }

    fn progress(&self, _: u32, _: u32) -> io::Result<()> {
        Ok(())
    }

    fn workers(&self) -> usize {
        1
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn raster_optimize_streams_scanned_pdf_larger_than_512_mib_without_full_read() -> Result<()> {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let mut rgb = vec![0u8; 400 * 500 * 3];
    for (idx, px) in rgb.chunks_exact_mut(3).enumerate() {
        let x = (idx % 400) as u32;
        let y = (idx / 400) as u32;
        let ink = if (y % 20) < 8 && (x % 15) < 5 { 160 } else { 0 };
        px[0] = 230u8.saturating_sub(ink);
        px[1] = 225u8.saturating_sub(ink / 2);
        px[2] = 220u8.saturating_sub(ink);
    }
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, 95)
        .encode(&rgb, 400, 500, jpeg_encoder::ColorType::Rgb)
        .unwrap();
    let mut img = Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 400,
            "Height" => 500,
            "BitsPerComponent" => 8,
            "ColorSpace" => "DeviceRGB",
            "Filter" => "DCTDecode",
        },
        jpeg,
    );
    img.allows_compression = false;
    let img_id = doc.add_object(img);
    let content_id = doc.add_object(Stream::new(
        Dictionary::new(),
        b"q 96 0 0 120 0 0 cm /Im0 Do Q\n".to_vec(),
    ));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 96.into(), 120.into()],
        "Resources" => dictionary! { "XObject" => dictionary! { "Im0" => img_id } },
        "Contents" => content_id,
    });
    doc.set_object(
        pages_id,
        dictionary! { "Type" => "Pages", "Count" => 1, "Kids" => vec![Object::Reference(page_id)] },
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    let mut raw = Vec::new();
    doc.save_to(&mut raw)?;

    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let root =
        std::env::temp_dir().join(format!("optimize-oversize-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&root)?;
    let host = VirtualOversizeHost {
        input: crate::padded_pdf::PaddedPdf::new(&raw, MAX_ENCODED_PDF_BYTES as u64 + 1024 * 1024),
        root: root.clone(),
    };
    assert!(host.input.total_len() > MAX_ENCODED_PDF_BYTES as u64);

    let options = OptimizeOptions {
        preset: OptimizePreset::BalancedScanned,
        settings: Some(OptimizeOverrides {
            max_dpi: Some(Some(150.0)),
            jpeg_quality: Some(72.0),
            ..Default::default()
        }),
        remove_pdfa: None,
        comparison_bytes: None,
    };
    let result = optimize(&host, &options);
    let output = host.scratch("output")?;
    let read_total = host.input.bytes_read.get();
    let _ = fs::remove_dir_all(&root);

    let report = result?;
    assert_eq!(report.outcome, OptimizeOutcome::Ready, "{report:?}");
    assert_eq!(report.page_count, 1);
    assert_eq!(report.diagnostics.replaced_pages, 1);
    assert!(
        read_total < 4 * 1024 * 1024,
        "raster optimize should stream pages rather than reading the full >512 MiB input (read {read_total} bytes)"
    );
    let out_bytes = output.expect("optimized output written");
    assert_eq!(out_bytes.len() as u64, report.optimized_bytes);
    assert!(report.optimized_bytes < raw.len() as u64);
    let parsed = Document::load_mem(&out_bytes)?;
    assert_eq!(parsed.get_pages().len(), 1);
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn raster_optimize_streams_over_512_mib_multi_stream_payload_with_bounded_memory() -> Result<()> {
    use std::cell::RefCell;

    enum Seg {
        Bytes(Vec<u8>),
        Fill { byte: u8, len: u64 },
    }

    fn segs_len(segs: &[Seg]) -> u64 {
        segs.iter()
            .map(|seg| match seg {
                Seg::Bytes(b) => b.len() as u64,
                Seg::Fill { len, .. } => *len,
            })
            .sum()
    }

    fn read_segs(segs: &[Seg], total: u64, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        if offset
            .checked_add(buffer.len() as u64)
            .is_none_or(|end| end > total)
        {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let mut pos = offset;
        let mut out = buffer;
        let mut cursor = 0u64;
        for seg in segs {
            if out.is_empty() {
                break;
            }
            let seg_len = match seg {
                Seg::Bytes(b) => b.len() as u64,
                Seg::Fill { len, .. } => *len,
            };
            let seg_end = cursor + seg_len;
            if pos < seg_end {
                let take = (seg_end - pos).min(out.len() as u64) as usize;
                match seg {
                    Seg::Bytes(b) => {
                        let start = (pos - cursor) as usize;
                        out[..take].copy_from_slice(&b[start..start + take]);
                    }
                    Seg::Fill { byte, .. } => out[..take].fill(*byte),
                }
                pos += take as u64;
                out = &mut out[take..];
            }
            cursor = seg_end;
        }
        Ok(())
    }

    struct StreamingOversizeHost {
        input: Vec<Seg>,
        input_total: u64,
        scratches: RefCell<HashMap<String, Vec<Seg>>>,
    }

    struct CompactWriter<'a> {
        host: &'a StreamingOversizeHost,
        name: String,
    }

    impl Write for CompactWriter<'_> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let fill = 0xA5u8;
            let min_run = 64usize;
            let mut map = self.host.scratches.borrow_mut();
            let segs = map.entry(self.name.clone()).or_default();
            let mut i = 0;
            while i < buf.len() {
                if buf[i] == fill {
                    let start = i;
                    while i < buf.len() && buf[i] == fill {
                        i += 1;
                    }
                    let run = i - start;
                    if run >= min_run {
                        if let Some(Seg::Fill { byte: 0xA5, len }) = segs.last_mut() {
                            *len += run as u64;
                            continue;
                        }
                        segs.push(Seg::Fill {
                            byte: fill,
                            len: run as u64,
                        });
                        continue;
                    }
                    if let Some(Seg::Bytes(existing)) = segs.last_mut() {
                        existing.extend_from_slice(&buf[start..i]);
                    } else {
                        segs.push(Seg::Bytes(buf[start..i].to_vec()));
                    }
                } else {
                    let start = i;
                    while i < buf.len() && buf[i] != fill {
                        i += 1;
                    }
                    if let Some(Seg::Bytes(existing)) = segs.last_mut() {
                        existing.extend_from_slice(&buf[start..i]);
                    } else {
                        segs.push(Seg::Bytes(buf[start..i].to_vec()));
                    }
                }
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Host for StreamingOversizeHost {
        fn input_len(&self, _: usize) -> io::Result<u64> {
            Ok(self.input_total)
        }

        fn read_at(&self, _: usize, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
            read_segs(&self.input, self.input_total, offset, buffer)
        }

        fn create(&self, name: &str) -> io::Result<Box<dyn Write + '_>> {
            self.scratches
                .borrow_mut()
                .insert(name.to_owned(), Vec::new());
            Ok(Box::new(CompactWriter {
                host: self,
                name: name.to_owned(),
            }))
        }

        fn scratch(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
            let map = self.scratches.borrow();
            let Some(segs) = map.get(name) else {
                return Ok(None);
            };
            let total = segs_len(segs);
            let mut out = vec![0u8; usize::try_from(total).map_err(io::Error::other)?];
            read_segs(segs, total, 0, &mut out)?;
            Ok(Some(out))
        }

        fn read_scratch_at(&self, name: &str, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
            let map = self.scratches.borrow();
            let segs = map.get(name).ok_or(io::ErrorKind::NotFound)?;
            read_segs(segs, segs_len(segs), offset, buffer)
        }

        fn rename(&self, from: &str, to: &str) -> io::Result<()> {
            let mut map = self.scratches.borrow_mut();
            let entry = map.remove(from).ok_or(io::ErrorKind::NotFound)?;
            map.insert(to.to_owned(), entry);
            Ok(())
        }

        fn remove(&self, name: &str) -> io::Result<()> {
            self.scratches.borrow_mut().remove(name);
            Ok(())
        }

        fn progress(&self, _: u32, _: u32) -> io::Result<()> {
            Ok(())
        }

        fn workers(&self) -> usize {
            1
        }
    }

    let mut rgb = vec![0u8; 400 * 500 * 3];
    for (idx, px) in rgb.chunks_exact_mut(3).enumerate() {
        let x = (idx % 400) as u32;
        let y = (idx / 400) as u32;
        let ink = if (y % 20) < 8 && (x % 15) < 5 { 160 } else { 0 };
        px[0] = 230u8.saturating_sub(ink);
        px[1] = 225u8.saturating_sub(ink / 2);
        px[2] = 220u8.saturating_sub(ink);
    }
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, 95)
        .encode(&rgb, 400, 500, jpeg_encoder::ColorType::Rgb)
        .unwrap();

    let stream_bytes: u64 = 260 * 1024 * 1024;
    let mut input = Vec::new();
    let mut total_len = 0u64;
    let mut offsets = Vec::new();
    let push_bytes = |input: &mut Vec<Seg>, total_len: &mut u64, data: &[u8]| {
        *total_len += data.len() as u64;
        input.push(Seg::Bytes(data.to_vec()));
    };
    let push_obj =
        |input: &mut Vec<Seg>, total_len: &mut u64, offsets: &mut Vec<u64>, body: &[u8]| {
            offsets.push(*total_len);
            push_bytes(input, total_len, body);
        };
    push_bytes(&mut input, &mut total_len, b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n");
    push_obj(
        &mut input,
        &mut total_len,
        &mut offsets,
        b"1 0 obj\n<</Type/Catalog/Pages 2 0 R>>\nendobj\n",
    );
    push_obj(
        &mut input,
        &mut total_len,
        &mut offsets,
        b"2 0 obj\n<</Type/Pages/Kids[3 0 R 4 0 R]/Count 2>>\nendobj\n",
    );
    push_obj(
        &mut input,
        &mut total_len,
        &mut offsets,
        b"3 0 obj\n<</Type/Page/Parent 2 0 R/MediaBox[0 0 96 120]/Resources<</XObject<</Im0 5 0 R>>>>/Contents 6 0 R>>\nendobj\n",
    );
    push_obj(
        &mut input,
        &mut total_len,
        &mut offsets,
        b"4 0 obj\n<</Type/Page/Parent 2 0 R/MediaBox[0 0 612 792]/Resources<</Font<</F1 7 0 R>>/XObject<</Im1 8 0 R /Im2 9 0 R>>>>/Contents 10 0 R>>\nendobj\n",
    );
    offsets.push(total_len);
    push_bytes(
        &mut input,
        &mut total_len,
        format!(
            "5 0 obj\n<</Type/XObject/Subtype/Image/Width 400/Height 500/BitsPerComponent 8/ColorSpace/DeviceRGB/Filter/DCTDecode/Length {}>>\nstream\n",
            jpeg.len()
        )
        .as_bytes(),
    );
    push_bytes(&mut input, &mut total_len, &jpeg);
    push_bytes(&mut input, &mut total_len, b"\nendstream\nendobj\n");
    let p1_content = b"q 96 0 0 120 0 0 cm /Im0 Do Q\n";
    push_obj(
        &mut input,
        &mut total_len,
        &mut offsets,
        format!(
            "6 0 obj\n<</Length {}>>\nstream\n{}endstream\nendobj\n",
            p1_content.len(),
            std::str::from_utf8(p1_content).unwrap()
        )
        .as_bytes(),
    );
    push_obj(
        &mut input,
        &mut total_len,
        &mut offsets,
        b"7 0 obj\n<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>\nendobj\n",
    );
    for obj_num in [8u32, 9u32] {
        offsets.push(total_len);
        push_bytes(
            &mut input,
            &mut total_len,
            format!(
                "{obj_num} 0 obj\n<</Type/XObject/Subtype/Image/Width 64/Height 64/BitsPerComponent 8/ColorSpace/DeviceRGB/Filter/JPXDecode/Length {stream_bytes}>>\nstream\n"
            )
            .as_bytes(),
        );
        total_len += stream_bytes;
        input.push(Seg::Fill {
            byte: 0xA5,
            len: stream_bytes,
        });
        push_bytes(&mut input, &mut total_len, b"\nendstream\nendobj\n");
    }
    let p2_content = b"BT /F1 12 Tf 72 720 Td (Mixed page stays untouched) Tj ET\nq 100 0 0 100 0 0 cm /Im1 Do Q\nq 100 0 0 100 120 0 cm /Im2 Do Q\n";
    push_obj(
        &mut input,
        &mut total_len,
        &mut offsets,
        format!(
            "10 0 obj\n<</Length {}>>\nstream\n{}endstream\nendobj\n",
            p2_content.len(),
            std::str::from_utf8(p2_content).unwrap()
        )
        .as_bytes(),
    );
    let xref_offset = total_len;
    let mut trailer = format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1);
    for off in &offsets {
        trailer.push_str(&format!("{off:010} 00000 n \n"));
    }
    trailer.push_str(&format!(
        "trailer\n<</Size {}/Root 1 0 R>>\nstartxref\n{xref_offset}\n%%EOF\n",
        offsets.len() + 1
    ));
    push_bytes(&mut input, &mut total_len, trailer.as_bytes());
    assert!(total_len > 520 * 1024 * 1024);

    let host = StreamingOversizeHost {
        input,
        input_total: total_len,
        scratches: RefCell::new(HashMap::new()),
    };
    let options = OptimizeOptions {
        preset: OptimizePreset::BalancedScanned,
        settings: Some(OptimizeOverrides {
            max_dpi: Some(Some(150.0)),
            jpeg_quality: Some(72.0),
            ..Default::default()
        }),
        remove_pdfa: None,
        comparison_bytes: None,
    };
    let report = optimize(&host, &options)?;
    assert_eq!(report.outcome, OptimizeOutcome::Ready, "{report:?}");
    assert_eq!(report.page_count, 2);
    assert_eq!(report.diagnostics.replaced_pages, 1);
    assert!(
        report.optimized_bytes > 520 * 1024 * 1024,
        "optimized output must carry both 260 MiB streams ({} bytes)",
        report.optimized_bytes
    );
    assert!(report.optimized_bytes < total_len);
    let scratches = host.scratches.borrow();
    let output_segs = scratches.get("output").expect("optimized output written");
    assert_eq!(segs_len(output_segs), report.optimized_bytes);
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn optimize_limits_retained_replacement_pictures_before_writing_a_revision() -> Result<()> {
    // Resume after rasterization with real single-page picture PDFs. Each saved
    // page replaces an 8 MiB image with a 4 MiB one, well below the page limit.
    fn scans(count: u32, height: u32) -> Result<Vec<u8>> {
        let mut doc = Document::with_version("1.7");
        let pages = doc.new_object_id();
        let mut image = Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Image", "Width" => 2048,
                "Height" => i64::from(height), "BitsPerComponent" => 8, "ColorSpace" => "DeviceGray",
            },
            vec![120; 2048 * height as usize],
        );
        image.allows_compression = false;
        let image = doc.add_object(image);
        let content = doc.add_object(Stream::new(
            Dictionary::new(),
            b"q 512 0 0 512 0 0 cm /Scan Do Q\n".to_vec(),
        ));
        let kids: Vec<_> = (0..count)
            .map(|_| {
                Object::Reference(doc.add_object(dictionary! {
                    "Type" => "Page", "Parent" => pages,
                    "MediaBox" => vec![0.into(), 0.into(), 512.into(), 512.into()],
                    "Resources" => dictionary! {"XObject" => dictionary! {"Scan" => image}},
                    "Contents" => content,
                }))
            })
            .collect();
        doc.set_object(
            pages,
            dictionary! {"Type" => "Pages", "Count" => i64::from(count), "Kids" => kids},
        );
        let root = doc.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages});
        doc.trailer.set("Root", root);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes)?;
        Ok(bytes)
    }
    let input = crate::padded_pdf::PaddedPdf::new(&scans(34, 4096)?, 513 * 1024 * 1024);
    let root = std::env::temp_dir().join(format!("optimize-budget-{}", std::process::id()));
    fs::create_dir(&root)?;
    let host = VirtualOversizeHost { input, root };
    let first = host.root.join("page-1.pdf");
    fs::write(&first, scans(1, 2048)?)?;
    for page in 2..=34 {
        fs::hard_link(&first, host.root.join(format!("page-{page}.pdf")))?;
    }
    let options = serde_json::from_value(json!({"preset":"balancedScanned"}))?;
    let result = optimize(&host, &options);
    let published = host.root.join("output").exists() || host.root.join("opt-raster-tail").exists();
    fs::remove_dir_all(&host.root)?;
    let error = result.unwrap_err();
    assert_eq!(
        error.downcast_ref::<NativeError>().unwrap().code,
        NativeErrorCode::TooLarge,
        "{error}"
    );
    assert!(
        error.to_string().contains("Optimizing the pictures"),
        "{error}"
    );
    assert!(!published);
    Ok(())
}
