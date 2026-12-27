#[path = "support/requests.rs"]
mod requests;

use lopdf::{dictionary, Dictionary, Document, Object};
use requests::{Op, Reply};
use std::{
    fs::{self, remove_file, write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

fn path(label: &str, extension: &str) -> PathBuf {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "evb-affine-{label}-{}-{nonce}-{sequence}.{extension}",
        std::process::id()
    ))
}

fn blank_page(file: &Path, rotation: i64) {
    let mut document = Document::with_version("1.7");
    let pages = document.new_object_id();
    let page = document.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages,
        "MediaBox" => vec![0.into(),0.into(),800.into(),800.into()],
        "Resources" => Dictionary::new(), "Rotate" => rotation,
    });
    document.set_object(
        pages,
        dictionary! {
            "Type" => "Pages", "Kids" => vec![Object::Reference(page)], "Count" => 1,
        },
    );
    let catalog = document.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages});
    document.trailer.set("Root", catalog);
    document.save(file).unwrap();
}

fn run_overlay_text(input: &Path, source: &Path, output: &Path, instructions: &Path) -> Reply {
    requests::run(
        Op::OverlayTextFile,
        &[input, source],
        Some(output),
        0,
        &[],
        &requests::payload(instructions),
    )
}

fn run_text_box_command(input: &Path, output: &Path, mutations: Option<&Path>) {
    let result = if let Some(mutations) = mutations {
        requests::mutations(input, output, mutations, "D:19700101000000Z", None)
    } else {
        requests::run(
            Op::ParseAnnotationsToSink,
            &[input],
            Some(output),
            0,
            &[],
            b"D:19700101000000Z",
        )
    };
    assert!(result.is_ok(), "{}", String::from_utf8_lossy(&result.error));
}

fn real_numbers(object: &Object) -> Vec<f64> {
    object
        .as_array()
        .unwrap()
        .iter()
        .map(|value| f64::from(value.as_float().unwrap()))
        .collect()
}

#[test]
fn cleanup_overlay_snaps_only_editable_text_box_geometry_and_can_save_and_clean_again() {
    // Cross the source/target page frames, including a turned box, and use
    // representative actual cleanup matrices instead of only a synthetic shear.
    let cases = [
        (0i64, 0i64, 0i64, 1.3f64, 1.0f64, 1.0f64, 0i64),
        (0, 90, 0, -4., 1., 1., 0),
        (90, 0, 0, 0., 1.001, 1., 0),
        (90, 90, 0, 0., 1.03, 1., 0),
        (0, 90, 90, 92., 1., 1., 90),
        (90, 90, 90, 92., 1.03, 0.97, 90),
    ];
    let read_entry = |pdf: &Path, parsed: &Path| {
        run_text_box_command(pdf, parsed, None);
        let entries = fs::read_to_string(parsed)
            .unwrap()
            .lines()
            .skip(1)
            .flat_map(|line| {
                serde_json::from_str::<serde_json::Value>(line).unwrap()["entries"]
                    .as_array()
                    .unwrap()
                    .clone()
            })
            .collect::<Vec<_>>();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["kind"], "text-box");
        entries.into_iter().next().unwrap()
    };
    let check_rect = |actual: &Object, expected: [f64; 4]| {
        for (actual, expected) in real_numbers(actual).iter().zip(expected) {
            assert!((actual - expected).abs() < 0.01, "{actual} vs {expected}");
        }
    };
    let centred = |x: f64, y: f64, w: f64, h: f64| [x - w / 2., y - h / 2., x + w / 2., y + h / 2.];
    for (source_rotation, box_rotation, target_rotation, degrees, sx, sy, quarter) in cases {
        let blank = path("affine-source-blank", "pdf");
        let source = path("affine-source", "pdf");
        let target = path("affine-target", "pdf");
        let output = path("affine-first-cleanup", "pdf");
        let edited = path("affine-edited", "pdf");
        let second = path("affine-second-cleanup", "pdf");
        let instructions = path("affine-instructions", "json");
        let mutations = path("affine-mutations", "json");
        let parsed = path("affine-parsed", "jsonl");
        blank_page(&blank, source_rotation);
        blank_page(&target, target_rotation);
        write(
            &mutations,
            serde_json::to_vec(&serde_json::json!({"textBoxes":[{
                "pageIndex":0,"stableKey":"affine-box","text":"Box","rect":[50.,40.,110.,80.],
                "rotation":box_rotation,"fontSize":8,"color":[0,0,0]
            }]}))
            .unwrap(),
        )
        .unwrap();
        run_text_box_command(&blank, &source, Some(&mutations));

        let scale = (sx * sy).sqrt();
        let (sin, cos) = degrees.to_radians().sin_cos();
        let (a, b, c, d) = (sx * cos, sx * sin, -sy * sin, sy * cos);
        let center = (300., 350.);
        let matrix = [
            a,
            b,
            c,
            d,
            center.0 - a * 80. - c * 60.,
            center.1 - b * 80. - d * 60.,
        ];
        let expected_rotation =
            (target_rotation - source_rotation + box_rotation - quarter).rem_euclid(360);
        let (w, h) = if source_rotation % 180 == target_rotation % 180 {
            (60. * scale, 40. * scale)
        } else {
            (40. * scale, 60. * scale)
        };
        let stored = centred(center.0, center.1, w, h);
        let (visible_w, visible_h) = if (box_rotation - quarter).rem_euclid(180) == 0 {
            (60. * scale, 40. * scale)
        } else {
            (40. * scale, 60. * scale)
        };
        let visible = centred(center.0, center.1, visible_w, visible_h);
        write(&instructions, serde_json::to_vec(&serde_json::json!({"pages":[{"sourcePageIndex":0,"outputPageIndex":0,"matrix":matrix}]})).unwrap()).unwrap();
        let result = run_overlay_text(&target, &source, &output, &instructions);
        assert!(result.is_ok(),"source Rotate {source_rotation}, box {box_rotation}, target Rotate {target_rotation}, angle {degrees}, scale {sx}/{sy}: {}",String::from_utf8_lossy(&result.error));
        let entry = read_entry(&output, &parsed);
        assert_eq!(entry["rotation"], expected_rotation);
        let font = entry["fontSize"].as_f64().unwrap();
        assert!((font - 8. * scale).abs() < 0.001);
        {
            let document = Document::load(&output).unwrap();
            let page = document.get_dictionary(document.get_pages()[&1]).unwrap();
            let annots = page.get(b"Annots").unwrap().as_array().unwrap();
            assert_eq!(annots.len(), 1);
            let annotation = document
                .get_dictionary(annots[0].as_reference().unwrap())
                .unwrap();
            check_rect(annotation.get(b"Rect").unwrap(), visible);
            let geometry = annotation
                .get(b"EVBTextGeometry")
                .unwrap()
                .as_dict()
                .unwrap();
            check_rect(geometry.get(b"Rect").unwrap(), stored);
            assert_eq!(
                geometry.get(b"PageRotation").unwrap().as_i64().unwrap(),
                target_rotation
            );
            assert_eq!(
                geometry.get(b"Rotation").unwrap().as_i64().unwrap(),
                expected_rotation
            );
            let normal = annotation
                .get(b"AP")
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"N")
                .unwrap()
                .as_reference()
                .unwrap();
            let appearance = document.get_object(normal).unwrap().as_stream().unwrap();
            check_rect(appearance.dict.get(b"BBox").unwrap(), visible);
            // Independently inspect the wrapper's effective transform. The
            // original EVB form maps its BBox to a zero-origin box.
            let (old_width, old_height) = if box_rotation % 180 == 0 {
                (60., 40.)
            } else {
                (40., 60.)
            };
            let old = centred(80., 60., old_width, old_height);
            let (sa, sb, sc, sd) = if quarter == 90 {
                (0., scale, -scale, 0.)
            } else {
                (scale, 0., 0., scale)
            };
            let ex = center.0 - sa * 80. - sc * 60.;
            let ey = center.1 - sb * 80. - sd * 60.;
            let expected = [
                sa,
                sb,
                sc,
                sd,
                sa * old[0] + sc * old[1] + ex,
                sb * old[0] + sd * old[1] + ey,
            ];
            let content = appearance
                .decompressed_content()
                .unwrap_or_else(|_| appearance.content.clone());
            let actual: Vec<f64> = std::str::from_utf8(&content)
                .unwrap()
                .split_whitespace()
                .filter_map(|operand| operand.parse().ok())
                .collect();
            assert_eq!(actual.len(), 6);
            for (actual, expected) in actual.iter().zip(expected) {
                assert!(
                    (actual - expected).abs() < 0.001,
                    "appearance transform {actual} vs {expected}"
                );
            }
        }

        write(&mutations, serde_json::to_vec(&serde_json::json!({"textBoxes":[{
            "pageIndex":0,"stableKey":"affine-box",
            "annotationId":format!("{}R{}",entry["objectNumber"],entry["generationNumber"]),
            "text":"OK","rect":stored,"rotation":expected_rotation,"fontSize":font,"color":[0,0,0]
        }]})).unwrap()).unwrap();
        run_text_box_command(&output, &edited, Some(&mutations));
        let edit = read_entry(&edited, &parsed);
        assert_eq!(edit["text"], "OK");
        assert_eq!(edit["rotation"], expected_rotation);

        let (sin, cos) = (-1.3f64).to_radians().sin_cos();
        let (x, y) = (center.0, center.1);
        let expected_center = (x * cos - y * sin + 4., x * sin + y * cos + 7.);
        write(&instructions, serde_json::to_vec(&serde_json::json!({"pages":[{"sourcePageIndex":0,"outputPageIndex":0,"matrix":[cos,sin,-sin,cos,4.,7.]}]})).unwrap()).unwrap();
        let result = run_overlay_text(&target, &edited, &second, &instructions);
        assert!(
            result.is_ok(),
            "second cleanup: {}",
            String::from_utf8_lossy(&result.error)
        );
        let second_entry = read_entry(&second, &parsed);
        assert_eq!(second_entry["text"], "OK");
        assert_eq!(second_entry["rotation"], expected_rotation);
        assert!((second_entry["fontSize"].as_f64().unwrap() - font).abs() < 0.001);
        let doc = Document::load(&second).unwrap();
        let page = doc.get_dictionary(doc.get_pages()[&1]).unwrap();
        let annot = doc
            .get_dictionary(
                page.get(b"Annots").unwrap().as_array().unwrap()[0]
                    .as_reference()
                    .unwrap(),
            )
            .unwrap();
        check_rect(
            annot.get(b"Rect").unwrap(),
            centred(expected_center.0, expected_center.1, visible_w, visible_h),
        );
        for file in [
            blank,
            source,
            target,
            output,
            edited,
            second,
            instructions,
            mutations,
            parsed,
        ] {
            remove_file(file).unwrap();
        }
    }
}

/// A text box the editor can no longer follow is copied like any other text
/// annotation and does not stop the file.
#[test]
fn cleanup_overlay_keeps_a_text_box_the_editor_cannot_follow() {
    let blank = path("ordinary-blank", "pdf");
    let source = path("ordinary-source", "pdf");
    let output = path("ordinary-output", "pdf");
    let instructions = path("ordinary-instructions", "json");
    let mutations = path("ordinary-mutations", "json");
    blank_page(&blank, 0);
    write(
        &mutations,
        serde_json::to_vec(&serde_json::json!({"textBoxes":[{
            "pageIndex":0,"stableKey":"ordinary-box","text":"Box","rect":[50.,40.,110.,80.],
            "rotation":0,"fontSize":8,"color":[0,0,0]
        }]}))
        .unwrap(),
    )
    .unwrap();
    // Another program moved the box; the scale takes its font above 512 pt.
    for (moved, scale) in [(30., 1.), (30., 2.), (0., 65.)] {
        run_text_box_command(&blank, &source, Some(&mutations));
        let mut document = Document::load(&source).unwrap();
        let page = document.get_pages()[&1];
        let annots = document.get_dictionary(page).unwrap().get(b"Annots");
        let id = annots.unwrap().as_array().unwrap()[0]
            .as_reference()
            .unwrap();
        let rect: [f32; 4] = [50. + moved, 40., 110. + moved, 80.];
        document
            .get_dictionary_mut(id)
            .unwrap()
            .set("Rect", rect.map(Object::from).to_vec());
        document.save(&source).unwrap();
        write(&instructions,serde_json::to_vec(&serde_json::json!({"pages":[{"sourcePageIndex":0,"outputPageIndex":0,"matrix":[scale,0.,0.,scale,5.,7.]}]})).unwrap()).unwrap();
        let result = run_overlay_text(&blank, &source, &output, &instructions);
        assert!(result.is_ok(), "{}", String::from_utf8_lossy(&result.error));
        let document = Document::load(&output).unwrap();
        let page = document.get_dictionary(document.get_pages()[&1]).unwrap();
        let annots = page.get(b"Annots").unwrap().as_array().unwrap();
        let annotation = document
            .get_dictionary(annots[0].as_reference().unwrap())
            .unwrap();
        let expected = [
            f64::from(rect[0]) * scale + 5.,
            f64::from(rect[1]) * scale + 7.,
            f64::from(rect[2]) * scale + 5.,
            f64::from(rect[3]) * scale + 7.,
        ];
        let actual = real_numbers(annotation.get(b"Rect").unwrap());
        for (actual, expected) in actual.iter().zip(expected) {
            assert!((actual - expected).abs() < 0.01, "{actual} vs {expected}");
        }
        assert_eq!(
            lopdf::decode_text_string(annotation.get(b"Contents").unwrap()).unwrap(),
            "Box"
        );
        assert!(!annotation.has(b"EVBTextGeometry"));
        assert!(annotation.has(b"AP"));
    }
    for file in [blank, source, output, instructions, mutations] {
        remove_file(file).unwrap();
    }
}

#[test]
fn cleanup_overlay_exact_similarity_receipts() {
    use sha2::{Digest, Sha256};

    let source_blank = path("exact-source-blank", "pdf");
    let source = path("exact-source", "pdf");
    let target = path("exact-target", "pdf");
    let output = path("exact-output", "pdf");
    let instructions = path("exact-instructions", "json");
    let mutations = path("exact-mutations", "json");
    blank_page(&source_blank, 90);
    blank_page(&target, 90);
    write(
        &mutations,
        serde_json::to_vec(&serde_json::json!({"textBoxes":[{
            "pageIndex":0,"stableKey":"exact-box","text":"Box","rect":[50.,40.,110.,80.],
            "rotation":90,"fontSize":8,"color":[0,0,0]
        }]}))
        .unwrap(),
    )
    .unwrap();
    run_text_box_command(&source_blank, &source, Some(&mutations));
    for matrix in [
        [1., 0., 0., 1., 5., 7.],
        [1.25, 0., 0., 1.25, 10., 20.],
        [0., 1., -1., 0., 400., 0.],
    ] {
        write(&instructions,serde_json::to_vec(&serde_json::json!({"pages":[{"sourcePageIndex":0,"outputPageIndex":0,"matrix":matrix}]})).unwrap()).unwrap();
        let result = run_overlay_text(&target, &source, &output, &instructions);
        assert!(result.is_ok(), "{}", String::from_utf8_lossy(&result.error));
        let document = Document::load(&output).unwrap();
        let page = document.get_dictionary(document.get_pages()[&1]).unwrap();
        let annotation = document
            .get_dictionary(
                page.get(b"Annots").unwrap().as_array().unwrap()[0]
                    .as_reference()
                    .unwrap(),
            )
            .unwrap();
        let normal = annotation
            .get(b"AP")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"N")
            .unwrap()
            .as_reference()
            .unwrap();
        let appearance = document.get_object(normal).unwrap().as_stream().unwrap();
        // Ignore the independently generated file trailer ID. Hash the actual
        // annotation geometry, font appearance and wrapper program.
        let fields = format!(
            "{:?}{:?}{:?}{:?}{:?}{:?}",
            annotation.get(b"Rect").unwrap(),
            annotation.get(b"Rotate").unwrap(),
            annotation.get(b"EVBTextGeometry").unwrap(),
            annotation.get(b"DA").unwrap(),
            appearance.dict.get(b"BBox").unwrap(),
            appearance
                .decompressed_content()
                .unwrap_or_else(|_| appearance.content.clone())
        );
        let digest = Sha256::digest(fields.as_bytes());
        eprintln!("EXACT {matrix:?} ANNOTATION SHA256 {digest:02x?}");
    }
    for file in [
        source_blank,
        source,
        target,
        output,
        instructions,
        mutations,
    ] {
        remove_file(file).unwrap();
    }
}
#[test]
fn cleanup_overlay_accepts_shear_but_refuses_mirror_singular_and_nonfinite() {
    let blank = path("shear-blank", "pdf");
    let source = path("shear-source", "pdf");
    let foreign = path("shear-foreign", "pdf");
    let target = path("shear-target", "pdf");
    let output = path("shear-output", "pdf");
    let mutations = path("shear-mutations", "json");
    let instructions = path("shear-instructions", "json");
    let parsed = path("shear-parse", "jsonl");
    blank_page(&blank, 0);
    blank_page(&target, 0);
    write(&mutations, br#"{"textBoxes":[{"pageIndex":0,"stableKey":"shear-box","text":"Box","rect":[20,30,60,45],"rotation":0,"fontSize":6,"color":[0,0,0]}]}"#).unwrap();
    run_text_box_command(&blank, &source, Some(&mutations));
    write(
        &instructions,
        br#"{"pages":[{"sourcePageIndex":0,"outputPageIndex":0,"matrix":[1,0,0.2,1,0,0]}]}"#,
    )
    .unwrap();
    let result = run_overlay_text(&target, &source, &output, &instructions);
    assert!(result.is_ok(), "{}", String::from_utf8_lossy(&result.error));
    run_text_box_command(&output, &parsed, None);
    let entry: serde_json::Value =
        serde_json::from_str(fs::read_to_string(&parsed).unwrap().lines().nth(1).unwrap()).unwrap();
    assert_eq!(entry["entries"][0]["kind"], "text-box");
    let read_rect = |pdf: &Path| {
        let doc = Document::load(pdf).unwrap();
        let page = doc.get_dictionary(doc.get_pages()[&1]).unwrap();
        let ann = doc
            .get_dictionary(
                page.get(b"Annots").unwrap().as_array().unwrap()[0]
                    .as_reference()
                    .unwrap(),
            )
            .unwrap();
        real_numbers(ann.get(b"Rect").unwrap())
    };
    assert_eq!(read_rect(&output), [27.5, 30., 67.5, 45.]);

    // The same foreign annotation receives the full affine, not the EVB snap.
    let mut doc = Document::load(&source).unwrap();
    let page = doc.get_dictionary(doc.get_pages()[&1]).unwrap();
    let id = page.get(b"Annots").unwrap().as_array().unwrap()[0]
        .as_reference()
        .unwrap();
    doc.get_dictionary_mut(id)
        .unwrap()
        .remove(b"EVBTextGeometry");
    doc.save(&foreign).unwrap();
    let result = run_overlay_text(&target, &foreign, &output, &instructions);
    assert!(result.is_ok(), "{}", String::from_utf8_lossy(&result.error));
    assert_eq!(read_rect(&output), [26., 30., 69., 45.]);

    for invalid in [
        r#"[-1,0,0,1,120,0]"#,
        r#"[1,2,2,4,0,0]"#,
        r#"[1,0,0,1,1e999,0]"#,
    ] {
        write(
            &instructions,
            format!(
                r#"{{"pages":[{{"sourcePageIndex":0,"outputPageIndex":0,"matrix":{invalid}}}]}}"#
            ),
        )
        .unwrap();
        write(&output, b"existing output").unwrap();
        let result = run_overlay_text(&target, &source, &output, &instructions);
        assert!(!result.is_ok(), "unexpected acceptance of {invalid}");
        assert_eq!(fs::read(&output).unwrap(), b"existing output");
    }

    for file in [
        blank,
        source,
        foreign,
        target,
        output,
        mutations,
        instructions,
        parsed,
    ] {
        remove_file(file).unwrap();
    }
}
