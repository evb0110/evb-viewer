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

#[test]
fn optimize_succeeds_up_to_255_level_page_tree_and_refuses_256() -> Result<()> {
    fn build_deep_image_pdf(depth: usize) -> Result<Vec<u8>> {
        let mut doc = Document::with_version("1.7");
        let image_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 8,
                "Height" => 8,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            vec![128u8; 64],
        ));
        let resources_id = doc.add_object(dictionary! {
            "XObject" => dictionary! { "Im0" => image_id },
        });
        let content_id = doc.add_object(Stream::new(
            Dictionary::new(),
            b"q 612 0 0 792 0 0 cm /Im0 Do Q".to_vec(),
        ));
        let mut parent_id: Option<ObjectId> = None;
        let mut root_pages_id = (0, 0);
        for level in 0..depth {
            let node_id = doc.new_object_id();
            if level == 0 {
                root_pages_id = node_id;
            }
            let mut dict = dictionary! {
                "Type" => "Pages",
                "Count" => 1,
                "Kids" => Vec::<Object>::new(),
            };
            if level == 0 {
                dict.set("MediaBox", vec![0.into(), 0.into(), 612.into(), 792.into()]);
                dict.set("Resources", resources_id);
            }
            if let Some(pid) = parent_id {
                dict.set("Parent", pid);
                doc.get_dictionary_mut(pid)?
                    .set("Kids", vec![node_id.into()]);
            }
            doc.objects.insert(node_id, Object::Dictionary(dict));
            parent_id = Some(node_id);
        }
        let leaf_parent = parent_id.expect("depth >= 1");
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => leaf_parent,
            "Contents" => content_id,
        });
        doc.get_dictionary_mut(leaf_parent)?
            .set("Kids", vec![page_id.into()]);
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => root_pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        let mut out = Vec::new();
        doc.save_to(&mut out)?;
        Ok(out)
    }

    let root = std::env::temp_dir().join(format!("optimize-depth-256-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir(&root)?;
    let options: OptimizeOptions = serde_json::from_value(json!({ "preset": "lossless" }))?;

    for depth in [101usize, 128, 255] {
        let host = Fixture {
            bytes: build_deep_image_pdf(depth)?,
            root: root.clone(),
        };
        let result = optimize(&host, &options)
            .unwrap_or_else(|err| panic!("optimize at depth {depth} should succeed: {err}"));
        assert!(
            matches!(
                result.outcome,
                OptimizeOutcome::Ready | OptimizeOutcome::NotSmaller
            ),
            "unexpected outcome at depth {depth}: {:?}",
            result.outcome
        );
        let _ = fs::remove_file(root.join("output"));
    }

    let host_256 = Fixture {
        bytes: build_deep_image_pdf(256)?,
        root: root.clone(),
    };
    assert!(
        optimize(&host_256, &options).is_err(),
        "depth 256 must remain rejected at PAGE_TREE_DEPTH_LIMIT"
    );

    fs::remove_dir_all(root)?;
    Ok(())
}
