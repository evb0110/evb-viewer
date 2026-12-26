use super::external_tool;
use super::requests::{self, Op, Reply};

use lopdf::{dictionary, Document, Object, Stream};
use std::fs::remove_file;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT_TEMP_ID: AtomicUsize = AtomicUsize::new(1);

fn temp_path(prefix: &str, extension: &str) -> PathBuf {
    let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "evb-ws07bc-{prefix}-{}-{id}.{extension}",
        std::process::id()
    ))
}

fn save_temp_pdf(prefix: &str, document: &mut Document) -> PathBuf {
    let path = temp_path(prefix, "pdf");
    document.save(&path).unwrap();
    path
}

fn run_print_layout(input: &Path, output: &Path, view_mode: &str, orientation: &str) -> Reply {
    requests::run(
        Op::PrintLayoutFile,
        &[input],
        Some(output),
        0,
        &[],
        format!("{} {}", view_mode, orientation).as_bytes(),
    )
}

struct PpmImage {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
}

impl PpmImage {
    fn count_pixels(&self, predicate: impl Fn((u8, u8, u8)) -> bool) -> usize {
        self.pixels
            .chunks_exact(3)
            .filter(|px| predicate((px[0], px[1], px[2])))
            .count()
    }

    fn bbox_matching(
        &self,
        predicate: impl Fn((u8, u8, u8)) -> bool,
    ) -> Option<(usize, usize, usize, usize)> {
        let mut min_x = usize::MAX;
        let mut min_y = usize::MAX;
        let mut max_x = 0usize;
        let mut max_y = 0usize;
        let mut found = false;
        for y in 0..self.height {
            for x in 0..self.width {
                let offset = (y * self.width + x) * 3;
                let rgb = (
                    self.pixels[offset],
                    self.pixels[offset + 1],
                    self.pixels[offset + 2],
                );
                if predicate(rgb) {
                    min_x = min_x.min(x);
                    min_y = min_y.min(y);
                    max_x = max_x.max(x);
                    max_y = max_y.max(y);
                    found = true;
                }
            }
        }
        found.then_some((min_x, min_y, max_x, max_y))
    }
}

fn parse_ppm(data: &[u8]) -> PpmImage {
    let mut idx = 0usize;
    let mut tokens = Vec::with_capacity(4);
    while tokens.len() < 4 {
        while data[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if data[idx] == b'#' {
            while data[idx] != b'\n' {
                idx += 1;
            }
            continue;
        }
        let start = idx;
        while !data[idx].is_ascii_whitespace() {
            idx += 1;
        }
        tokens.push(std::str::from_utf8(&data[start..idx]).unwrap().to_string());
    }
    assert_eq!(tokens[0], "P6");
    let width: usize = tokens[1].parse().unwrap();
    let height: usize = tokens[2].parse().unwrap();
    assert_eq!(tokens[3], "255");
    idx += 1;
    PpmImage {
        width,
        height,
        pixels: data[idx..idx + width * height * 3].to_vec(),
    }
}

fn render_pdftoppm(pdf: &Path, dpi: &str) -> PpmImage {
    let bin = external_tool::tool_path("PDFTOPPM_PATH", "poppler", "pdftoppm");
    let output = Command::new(bin)
        .args([
            "-r",
            dpi,
            "-f",
            "1",
            "-l",
            "1",
            "-aa",
            "no",
            "-aaVector",
            "no",
            "-singlefile",
        ])
        .arg(pdf)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "pdftoppm failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    parse_ppm(&output.stdout)
}

fn render_gs_ppm(pdf: &Path, dpi: &str) -> Option<PpmImage> {
    // Ghostscript can exit successfully even when its sandbox rejects the
    // destination file. Read the image directly, as we do for pdftoppm.
    let output = Command::new("gs")
        .args([
            "-q",
            "-dBATCH",
            "-dNOPAUSE",
            "-dSAFER",
            "-dPrinted=true",
            "-sDEVICE=ppmraw",
            &format!("-r{dpi}"),
            "-dFirstPage=1",
            "-dLastPage=1",
            "-sOutputFile=-",
        ])
        .arg(pdf)
        .output()
        .ok()?;
    assert!(
        output.status.success() && output.stdout.starts_with(b"P6"),
        "gs failed to render a PPM: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Some(parse_ppm(&output.stdout))
}

fn is_red((r, g, b): (u8, u8, u8)) -> bool {
    r > 200 && g < 60 && b < 60
}

fn is_green((r, g, b): (u8, u8, u8)) -> bool {
    g > 150 && r < 60 && b < 60
}

fn is_blue((r, g, b): (u8, u8, u8)) -> bool {
    b > 200 && r < 60 && g < 60
}

fn is_non_white((r, g, b): (u8, u8, u8)) -> bool {
    r < 245 || g < 245 || b < 245
}

#[test]
fn l08_composed_print_preserves_ocg_print_state_and_freezes_ve_ocmd() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let off_group = doc.add_object(dictionary! {
        "Type" => "OCG",
        "Name" => Object::string_literal("Hidden layer"),
    });
    let no_print_group = doc.add_object(dictionary! {
        "Type" => "OCG",
        "Name" => Object::string_literal("No print layer"),
        "Usage" => dictionary! {
            "View" => dictionary! { "ViewState" => "ON" },
            "Print" => dictionary! { "PrintState" => "OFF" },
        },
    });
    let print_only_group = doc.add_object(dictionary! {
        "Type" => "OCG",
        "Name" => Object::string_literal("Print only layer"),
        "Usage" => dictionary! {
            "View" => dictionary! { "ViewState" => "OFF" },
            "Print" => dictionary! { "PrintState" => "ON" },
        },
    });
    // OCMD with /VE [/Not off_group] paired with /P /AnyOn (Poppler vs GS divergence unless frozen!)
    let ve_ocmd = doc.add_object(dictionary! {
        "Type" => "OCMD",
        "OCGs" => vec![off_group.into()],
        "P" => "AnyOn",
        "VE" => vec![Object::Name(b"Not".to_vec()), off_group.into()],
    });
    // Annotation gated by OFF group must not appear or warn.
    let gated_ap = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 50.into(), 50.into()],
            "Resources" => dictionary! {},
        },
        b"1 0 0 rg 0 0 50 50 re f".to_vec(),
    ));
    let gated_annot = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Square",
        "Rect" => vec![150.into(), 10.into(), 190.into(), 50.into()],
        "F" => 4,
        "OC" => off_group,
        "AP" => dictionary! { "N" => gated_ap },
    });
    let content = doc.add_object(Stream::new(
        dictionary! {},
        b"/OC /OffLayer BDC 1 0 0 rg 10 10 30 30 re f EMC \
          /OC /NoPrint BDC 1 0 0 rg 50 10 30 30 re f EMC \
          /OC /PrintOnly BDC 0 0.8 0 rg 10 55 30 30 re f EMC \
          /OC /VeNot BDC 0 0 1 rg 90 55 30 30 re f EMC"
            .to_vec(),
    ));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        "Resources" => dictionary! {
            "Properties" => dictionary! {
                "OffLayer" => off_group,
                "NoPrint" => no_print_group,
                "PrintOnly" => print_only_group,
                "VeNot" => ve_ocmd,
            },
        },
        "Contents" => content,
        "Annots" => vec![gated_annot.into()],
    });
    doc.set_object(
        pages_id,
        dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
    );
    let catalog = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "OCProperties" => dictionary! {
            "OCGs" => vec![off_group.into(), no_print_group.into(), print_only_group.into()],
            "D" => dictionary! {
                "BaseState" => "ON",
                "OFF" => vec![off_group.into(), print_only_group.into()],
                "AS" => vec![dictionary! {
                    "Event" => "Print",
                    "Category" => vec![Object::Name(b"Print".to_vec())],
                    "OCGs" => vec![no_print_group.into(), print_only_group.into()],
                }.into()],
            },
        },
    });
    doc.trailer.set("Root", catalog);

    let input = save_temp_pdf("l08-in", &mut doc);
    let output = temp_path("l08-out", "pdf");
    let res = run_print_layout(&input, &output, "single", "landscape");
    assert!(
        res.is_ok(),
        "print-layout failed: {}",
        String::from_utf8_lossy(&res.error)
    );
    let report: serde_json::Value = serde_json::from_slice(&res.data).unwrap();
    assert_eq!(report["omittedAnnotationCount"], 0);

    // Poppler check: 0 red pixels (hidden + no-print + gated annot), green prints (print-only), blue prints (/VE /Not).
    let poppler_img = render_pdftoppm(&output, "72");
    assert_eq!(
        poppler_img.count_pixels(is_red),
        0,
        "hidden/no-print red leaked in Poppler"
    );
    assert!(
        poppler_img.count_pixels(is_green) > 50,
        "print-only green missing in Poppler"
    );
    assert!(
        poppler_img.count_pixels(is_blue) > 50,
        "/VE /Not blue missing in Poppler"
    );

    // Ghostscript check: agrees with Poppler on all three!
    if let Some(gs_img) = render_gs_ppm(&output, "72") {
        assert_eq!(
            gs_img.count_pixels(is_red),
            0,
            "hidden/no-print red leaked in GS"
        );
        assert!(
            gs_img.count_pixels(is_green) > 50,
            "print-only green missing in GS"
        );
        assert!(
            gs_img.count_pixels(is_blue) > 50,
            "/VE /Not blue missing in GS"
        );
    }

    // Verify composed PDF stripped /Usage from OCGs and froze /VE out of OCMD.
    let composed = Document::load(&output).unwrap();
    for obj in composed.objects.values() {
        if let Ok(dict) = obj.as_dict() {
            if dict.get(b"Type").and_then(Object::as_name).ok() == Some(b"OCG") {
                assert!(!dict.has(b"Usage"), "composed OCG still has /Usage");
            }
            if dict.get(b"Type").and_then(Object::as_name).ok() == Some(b"OCMD") {
                assert!(!dict.has(b"VE"), "composed OCMD still has unfrozen /VE");
            }
        }
    }

    let _ = remove_file(input);
    let _ = remove_file(output);
}

#[test]
fn l41_page_group_moves_to_page_form_and_annotations_paint_above_it() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let annot_ap = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 60.into(), 40.into()],
            "Resources" => dictionary! {},
        },
        b"0 1 0 rg 0 0 60 40 re f".to_vec(),
    ));
    let annot = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Square",
        "Rect" => vec![150.into(), 100.into(), 210.into(), 140.into()],
        "F" => 4,
        "AP" => dictionary! { "N" => annot_ap },
    });
    let content = doc.add_object(Stream::new(
        dictionary! {},
        b"1 0 0 rg 0 0 240 180 re f q /Difference gs 0 0 1 rg 20 20 120 100 re f Q".to_vec(),
    ));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 240.into(), 180.into()],
        "Resources" => dictionary! {
            "ExtGState" => dictionary! { "Difference" => dictionary! { "BM" => "Difference" } },
        },
        "Group" => dictionary! { "S" => "Transparency", "CS" => "DeviceCMYK", "I" => true },
        "Contents" => content,
        "Annots" => vec![annot.into()],
    });
    doc.set_object(
        pages_id,
        dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog);

    let input = save_temp_pdf("l41-in", &mut doc);
    let output = temp_path("l41-out", "pdf");
    let res = run_print_layout(&input, &output, "single", "landscape");
    assert!(res.is_ok(), "{}", String::from_utf8_lossy(&res.error));

    let composed = Document::load(&output).unwrap();
    let sheet_id = *composed.get_pages().get(&1).unwrap();
    let sheet = composed.get_dictionary(sheet_id).unwrap();
    assert!(
        !sheet.has(b"Group"),
        "sheet page must not inherit page /Group"
    );
    let xobjects = sheet
        .get(b"Resources")
        .and_then(Object::as_dict)
        .and_then(|r| r.get(b"XObject"))
        .and_then(Object::as_dict)
        .unwrap();
    let p0_id = xobjects.get(b"P0").unwrap().as_reference().unwrap();
    let p0 = composed.get_object(p0_id).unwrap().as_stream().unwrap();
    let group = p0.dict.get(b"Group").unwrap().as_dict().unwrap();
    assert_eq!(group.get(b"CS").unwrap().as_name().unwrap(), b"DeviceCMYK");
    assert!(group.get(b"I").unwrap().as_bool().unwrap());
    let annot_xobj_id = xobjects
        .get(b"PrintAnnot0")
        .unwrap()
        .as_reference()
        .unwrap();
    let annot_xobj = composed
        .get_object(annot_xobj_id)
        .unwrap()
        .as_stream()
        .unwrap();
    assert!(
        !annot_xobj.dict.has(b"Group"),
        "annotation AP must not gain page /Group"
    );

    // Verify green annotation renders visibly above the CMYK group in Ghostscript & Poppler.
    let poppler_img = render_pdftoppm(&output, "72");
    assert!(poppler_img.count_pixels(is_green) > 100);
    if let Some(gs_img) = render_gs_ppm(&output, "72") {
        assert!(gs_img.count_pixels(is_green) > 100);
        // Under DeviceCMYK isolated /Group, red+blue Difference yields dark blend (not RGB magenta 255,0,255).
        let magenta = gs_img.count_pixels(|(r, g, b)| r > 240 && g < 20 && b > 240);
        assert_eq!(magenta, 0, "CMYK group blend leaked into RGB magenta");
    }

    let _ = remove_file(input);
    let _ = remove_file(output);
}

#[test]
fn l42_norotate_counter_rotates_and_clips_across_rotations() {
    for rotation in [90_i64, 180, 270] {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let ap = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 80.into(), 40.into()],
                "Resources" => dictionary! {},
            },
            b"1 0 0 rg 0 0 20 40 re f 0 0 1 rg 20 0 60 20 re f".to_vec(),
        ));
        let annot = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Square",
            "Rect" => vec![60.into(), 65.into(), 140.into(), 105.into()],
            "F" => 20, // Print (4) | NoRotate (16)
            "AP" => dictionary! { "N" => ap },
        });
        let content = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 240.into(), 180.into()],
            "CropBox" => vec![10.into(), 20.into(), 210.into(), 160.into()],
            "Rotate" => rotation,
            "UserUnit" => 2,
            "Contents" => content,
            "Annots" => vec![annot.into()],
        });
        doc.set_object(
            pages_id,
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog);

        let input = save_temp_pdf(&format!("l42-r{rotation}-in"), &mut doc);
        let output = temp_path(&format!("l42-r{rotation}-out"), "pdf");
        let res = run_print_layout(&input, &output, "single", "portrait");
        assert!(res.is_ok(), "{}", String::from_utf8_lossy(&res.error));

        let img = render_pdftoppm(&output, "72");
        let red_box = img.bbox_matching(is_red).expect("red arm painted");
        let blue_box = img.bbox_matching(is_blue).expect("blue arm painted");
        // In upright orientation, the red bar [0..20, 0..40] is to the LEFT of the blue bar [20..80, 0..20]
        // and taller (spanning above the blue bar's top y, since image y grows downward).
        assert!(
            red_box.2 <= blue_box.0 + 2,
            "rotation {rotation}: red arm ({red_box:?}) should be left of blue arm ({blue_box:?})"
        );
        assert!(
            red_box.1 < blue_box.1,
            "rotation {rotation}: red arm top ({}) should be above blue arm top ({})",
            red_box.1,
            blue_box.1
        );

        let _ = remove_file(input);
        let _ = remove_file(output);
    }
}

#[test]
fn l38_l39_l40_l43_markups_widgets_rect_dangling_flags_and_omission_report() {
    // 1. L-39: inverted Rect vs normal Rect produce identical rendered pixels.
    let make_rect_doc = |rect: [i64; 4]| {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let ap = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![10.into(), 20.into(), 90.into(), 60.into()],
                "Matrix" => vec![1.into(), 0.2.into(), 0.into(), 1.into(), 7.into(), 13.into()],
                "Resources" => dictionary! {},
            },
            b"1 0 0 rg 10 20 80 40 re f".to_vec(),
        ));
        let annot = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Square",
            "Rect" => rect.map(Object::Integer).to_vec(),
            "F" => 4,
            "AP" => dictionary! { "N" => ap },
        });
        let content = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 240.into(), 180.into()],
            "Contents" => content,
            "Annots" => vec![annot.into()],
        });
        doc.set_object(
            pages_id,
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog);
        doc
    };
    let in_norm = save_temp_pdf("l39-norm", &mut make_rect_doc([40, 60, 120, 100]));
    let in_inv = save_temp_pdf("l39-inv", &mut make_rect_doc([120, 100, 40, 60]));
    let out_norm = temp_path("l39-norm-out", "pdf");
    let out_inv = temp_path("l39-inv-out", "pdf");
    assert!(run_print_layout(&in_norm, &out_norm, "single", "landscape").is_ok());
    assert!(run_print_layout(&in_inv, &out_inv, "single", "landscape").is_ok());
    let ppm_norm = render_pdftoppm(&out_norm, "72");
    let ppm_inv = render_pdftoppm(&out_inv, "72");
    assert!(ppm_norm.count_pixels(is_red) > 100);
    assert_eq!(ppm_norm.pixels, ppm_inv.pixels);
    for p in [&in_norm, &in_inv, &out_norm, &out_inv] {
        let _ = remove_file(p);
    }

    // 2. L-40: null means no annotations. A dangling list cannot be
    // flattened safely, so printing must fail without publishing a PDF.
    let mut dangling_doc = Document::with_version("1.7");
    let pages_id = dangling_doc.new_object_id();
    let content = dangling_doc.add_object(Stream::new(dictionary! {}, Vec::new()));
    let page_id = dangling_doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 240.into(), 180.into()],
        "Contents" => content,
        "Annots" => Object::Reference((999, 0)),
    });
    dangling_doc.set_object(
        pages_id,
        dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
    );
    let catalog = dangling_doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    dangling_doc.trailer.set("Root", catalog);
    let in_dangling = save_temp_pdf("l40-dangling", &mut dangling_doc);
    let out_dangling = temp_path("l40-dangling-out", "pdf");
    let res = run_print_layout(&in_dangling, &out_dangling, "single", "landscape");
    assert!(!res.is_ok());
    assert!(String::from_utf8_lossy(&res.error).contains("999R0"));
    assert!(!out_dangling.exists());
    let _ = remove_file(in_dangling);

    dangling_doc
        .get_dictionary_mut(page_id)
        .unwrap()
        .set("Annots", Object::Null);
    let in_null = save_temp_pdf("l40-null", &mut dangling_doc);
    let out_null = temp_path("l40-null-out", "pdf");
    let res = run_print_layout(&in_null, &out_null, "single", "landscape");
    assert!(res.is_ok(), "{}", String::from_utf8_lossy(&res.error));
    let report: serde_json::Value = serde_json::from_slice(&res.data).unwrap();
    assert_eq!(report["omittedAnnotationCount"], 0);
    assert_eq!(Document::load(&out_null).unwrap().get_pages().len(), 1);
    let _ = remove_file(in_null);
    let _ = remove_file(out_null);

    // 3. L-43: standard subtype Invisible+Print (F=5) and NoView+Print (F=36) paint; Hidden+Print (F=6) stays blank.
    for (flags, expect_red) in [(5, true), (36, true), (6, false)] {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let ap = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 80.into(), 40.into()],
                "Resources" => dictionary! {},
            },
            b"1 0 0 rg 0 0 80 40 re f".to_vec(),
        ));
        let annot = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Square",
            "Rect" => vec![40.into(), 60.into(), 120.into(), 100.into()],
            "F" => flags,
            "AP" => dictionary! { "N" => ap },
        });
        let content = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 240.into(), 180.into()],
            "Contents" => content,
            "Annots" => vec![annot.into()],
        });
        doc.set_object(
            pages_id,
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog);
        let inp = save_temp_pdf(&format!("l43-f{flags}"), &mut doc);
        let out = temp_path(&format!("l43-f{flags}-out"), "pdf");
        assert!(run_print_layout(&inp, &out, "single", "landscape").is_ok());
        let img = render_pdftoppm(&out, "72");
        if expect_red {
            assert!(img.count_pixels(is_red) > 100, "flags={flags} must paint");
        } else {
            assert_eq!(img.count_pixels(is_red), 0, "flags={flags} must stay blank");
        }
        let _ = remove_file(inp);
        let _ = remove_file(out);
    }

    // 4. L-38: markups (ISO & Adobe quads, slanted squiggly), Tx widget, Btn checkbox/radio,
    //    and unsupported Choice widget emitting typed omission warning.
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let hl_iso = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Highlight",
        "Rect" => vec![20.into(), 140.into(), 100.into(), 160.into()],
        "F" => 4,
        "C" => vec![0.into(), 0.8.into(), 0.into()],
        "QuadPoints" => vec![20.into(), 140.into(), 100.into(), 140.into(), 100.into(), 160.into(), 20.into(), 160.into()],
    });
    let sq_slanted = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Squiggly",
        "Rect" => vec![110.into(), 120.into(), 200.into(), 170.into()],
        "F" => 4,
        "C" => vec![1.into(), 0.into(), 0.into()],
        "QuadPoints" => vec![115.into(), 130.into(), 190.into(), 145.into(), 186.into(), 163.into(), 111.into(), 148.into()],
    });
    let tx_widget = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Tx",
        "T" => Object::string_literal("name"),
        "V" => Object::string_literal("Printed Value"),
        "Rect" => vec![20.into(), 80.into(), 180.into(), 110.into()],
        "F" => 4,
    });
    let yes_ap = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 20.into(), 20.into()],
            "Resources" => dictionary! {},
        },
        b"0 0 1 rg 0 0 20 20 re f".to_vec(),
    ));
    let off_ap = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 20.into(), 20.into()],
            "Resources" => dictionary! {},
        },
        Vec::new(),
    ));
    let chk_no_as = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Btn",
        "T" => Object::string_literal("agree"),
        "V" => "Yes",
        "Rect" => vec![20.into(), 40.into(), 40.into(), 60.into()],
        "F" => 4,
        "AP" => dictionary! { "N" => dictionary! { "Yes" => yes_ap, "Off" => off_ap } },
    });
    let ch_widget = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Ch",
        "T" => Object::string_literal("combo"),
        "V" => Object::string_literal("ChoiceA"),
        "Rect" => vec![60.into(), 40.into(), 140.into(), 60.into()],
        "F" => 4,
    });
    let btn_pushbutton = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Btn",
        "Ff" => 1 << 16,
        "T" => Object::string_literal("push"),
        "Rect" => vec![150.into(), 40.into(), 210.into(), 60.into()],
        "F" => 4,
    });
    let content = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 240.into(), 180.into()],
        "Contents" => content,
        "Annots" => vec![
            hl_iso.into(),
            sq_slanted.into(),
            tx_widget.into(),
            chk_no_as.into(),
            ch_widget.into(),
            btn_pushbutton.into(),
        ],
    });
    doc.set_object(
        pages_id,
        dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
    );
    let acroform = doc.add_object(dictionary! {
        "Fields" => vec![tx_widget.into(), chk_no_as.into(), ch_widget.into(), btn_pushbutton.into()],
        "DR" => dictionary! { "Font" => dictionary! { "Helv" => font } },
        "DA" => Object::string_literal("/Helv 0 Tf 0 g"),
    });
    let catalog = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "AcroForm" => acroform,
    });
    doc.trailer.set("Root", catalog);

    let inp = save_temp_pdf("l38-in", &mut doc);
    let out = temp_path("l38-out", "pdf");
    let res = run_print_layout(&inp, &out, "single", "landscape");
    assert!(res.is_ok(), "{}", String::from_utf8_lossy(&res.error));
    let report: serde_json::Value = serde_json::from_slice(&res.data).unwrap();
    assert_eq!(report["omittedAnnotationCount"], 1);
    assert_eq!(
        report["warnings"][0]["code"],
        "annotation-appearance-omitted"
    );
    assert_eq!(report["warnings"][0]["pageNumber"], 1);
    assert_eq!(report["warnings"][0]["annotationIndex"], 6);
    assert_eq!(report["warnings"][0]["reason"], "unsupported-widget");

    let img = render_pdftoppm(&out, "72");
    assert!(img.count_pixels(is_green) > 100, "ISO Highlight must paint");
    assert!(img.count_pixels(is_red) > 10, "Slanted Squiggly must paint");
    assert!(
        img.count_pixels(is_blue) > 50,
        "Checkbox without /AS must paint /Yes AP"
    );
    assert!(
        img.count_pixels(is_non_white) > 500,
        "Text widget must paint"
    );

    let text_out = Command::new(external_tool::tool_path(
        "PDFTOTEXT_PATH",
        "poppler",
        "pdftotext",
    ))
    .arg(&out)
    .arg("-")
    .output()
    .unwrap();
    assert!(text_out.status.success());
    let extracted = String::from_utf8_lossy(&text_out.stdout);
    assert!(
        extracted.contains("Printed Value"),
        "Expected Tx widget value in pdftotext, got: {extracted:?}"
    );
    assert!(
        extracted.contains("ChoiceA"),
        "Expected Ch widget value in pdftotext, got: {extracted:?}"
    );

    let _ = remove_file(inp);
    let _ = remove_file(out);
}

#[test]
fn l38_radio_kids_opt_ambiguous_password_and_bounded_warning_sample() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });

    // Unambiguous radio group via /Parent + /Kids + /Opt (no /AP, no /AS): only kid2 gets dot.
    let radio_parent = doc.new_object_id();
    let radio_kid1 = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "Parent" => radio_parent,
        "Rect" => vec![20.into(), 140.into(), 40.into(), 160.into()],
        "F" => 4,
        "MK" => dictionary! { "BG" => vec![0.95.into()], "BC" => vec![0.into(), 0.into(), 0.into()] },
    });
    let radio_kid2 = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "Parent" => radio_parent,
        "Rect" => vec![50.into(), 140.into(), 70.into(), 160.into()],
        "F" => 4,
        "MK" => dictionary! { "BG" => vec![0.95.into()], "BC" => vec![0.into(), 0.into(), 0.into()] },
    });
    doc.set_object(
        radio_parent,
        dictionary! {
            "FT" => "Btn",
            "Ff" => 1 << 15, // Radio
            "T" => Object::string_literal("choice"),
            "V" => Object::string_literal("OptionB"),
            "Opt" => vec![Object::string_literal("OptionA"), Object::string_literal("OptionB")],
            "Kids" => vec![radio_kid1.into(), radio_kid2.into()],
        },
    );

    // Ambiguous radio group: /V /Yes without /Opt or /AS across 2 kids without /AP.
    let amb_parent = doc.new_object_id();
    let amb_kid1 = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "Parent" => amb_parent,
        "Rect" => vec![90.into(), 140.into(), 110.into(), 160.into()],
        "F" => 4,
    });
    let amb_kid2 = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "Parent" => amb_parent,
        "Rect" => vec![120.into(), 140.into(), 140.into(), 160.into()],
        "F" => 4,
    });
    doc.set_object(
        amb_parent,
        dictionary! {
            "FT" => "Btn",
            "Ff" => 1 << 15,
            "T" => Object::string_literal("amb"),
            "V" => "Yes",
            "Kids" => vec![amb_kid1.into(), amb_kid2.into()],
        },
    );

    // A usable stored appearance may itself reveal the password.
    let plaintext = doc.add_object(Stream::new(
        dictionary! {
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 160.into(), 30.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "Helv" => font } },
        },
        b"BT /Helv 12 Tf 2 8 Td (TopSecret) Tj ET".to_vec(),
    ));
    let pw_widget = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Tx",
        "Ff" => 1 << 13, // Password
        "T" => Object::string_literal("secret"),
        "V" => Object::string_literal("TopSecret"),
        "AP" => dictionary! { "N" => plaintext },
        "Rect" => vec![20.into(), 90.into(), 180.into(), 120.into()],
        "F" => 4,
    });

    // Transparent /C [] Highlight produces intentional empty AP (no warning).
    let transparent_hl = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Highlight",
        "Rect" => vec![20.into(), 60.into(), 100.into(), 80.into()],
        "F" => 4,
        "C" => Vec::<Object>::new(),
        "QuadPoints" => vec![20.into(), 60.into(), 100.into(), 60.into(), 100.into(), 80.into(), 20.into(), 80.into()],
    });

    // Add 35 unsupported Pushbutton widgets to verify sample is capped at 32 while total is accurate.
    let mut annots: Vec<Object> = vec![
        radio_kid1.into(),
        radio_kid2.into(),
        amb_kid1.into(),
        amb_kid2.into(),
        pw_widget.into(),
        transparent_hl.into(),
    ];
    for i in 0..35 {
        let push = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "FT" => "Btn",
            "Ff" => 1 << 16,
            "T" => Object::string_literal(format!("push_{i}")),
            "Rect" => vec![10.into(), 10.into(), 30.into(), 25.into()],
            "F" => 4,
        });
        annots.push(push.into());
    }

    let content = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 240.into(), 180.into()],
        "Contents" => content,
        "Annots" => annots,
    });
    doc.set_object(
        pages_id,
        dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
    );
    let acroform = doc.add_object(dictionary! {
        "Fields" => vec![radio_parent.into(), amb_parent.into(), pw_widget.into()],
        "DR" => dictionary! { "Font" => dictionary! { "Helv" => font } },
        "DA" => Object::string_literal("/Helv 12 Tf 0 g"),
    });
    let catalog = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "AcroForm" => acroform,
    });
    doc.trailer.set("Root", catalog);

    let inp = save_temp_pdf("l38-adv-in", &mut doc);
    let out = temp_path("l38-adv-out", "pdf");
    let res = run_print_layout(&inp, &out, "single", "landscape");
    assert!(res.is_ok(), "{}", String::from_utf8_lossy(&res.error));
    let report: serde_json::Value = serde_json::from_slice(&res.data).unwrap();
    // 2 ambiguous radio kids + 35 unsupported Pushbutton widgets = 37 total, sample capped at 32.
    assert_eq!(report["omittedAnnotationCount"], 37);
    let warnings = report["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 32);
    assert_eq!(warnings[0]["reason"], "ambiguous-widget-state");
    assert_eq!(warnings[0]["annotationIndex"], 3);
    assert_eq!(warnings[1]["reason"], "ambiguous-widget-state");
    assert_eq!(warnings[1]["annotationIndex"], 4);
    assert_eq!(warnings[2]["reason"], "unsupported-widget");
    assert_eq!(warnings[2]["annotationIndex"], 7);

    // Password field must not leak plaintext; asterisks must be printed instead.
    let txt = String::from_utf8_lossy(
        &Command::new(external_tool::tool_path(
            "PDFTOTEXT_PATH",
            "poppler",
            "pdftotext",
        ))
        .arg(&out)
        .arg("-")
        .output()
        .unwrap()
        .stdout,
    )
    .into_owned();
    assert!(!txt.contains("TopSecret"), "Password value leaked: {txt:?}");
    assert!(
        txt.contains("*********"),
        "Expected masked password in pdftotext: {txt:?}"
    );

    let auto = temp_path("password-auto", "pdf");
    let reply = run_print_layout(&inp, &auto, "single", "auto");
    assert!(reply.is_ok());
    let auto_report: serde_json::Value = serde_json::from_slice(&reply.data).unwrap();
    assert_eq!(auto_report["omittedAnnotationCount"], 37);
    assert_eq!(auto_report["warnings"], report["warnings"]);
    if let Some(text) = extract_gs_printed_text(&auto) {
        assert!(!text.contains("TopSecret"), "{text}");
        assert!(text.contains("*********"), "{text}");
    }
    let _ = remove_file(auto);
    let _ = remove_file(inp);
    let _ = remove_file(out);
}

fn count_pixels_in_pdf_rect(
    img: &PpmImage,
    page_height_pt: f64,
    dpi: f64,
    rect: [f64; 4],
    predicate: impl Fn((u8, u8, u8)) -> bool,
) -> usize {
    let scale = dpi / 72.0;
    let x0 = ((rect[0] * scale).floor().max(0.0) as usize).min(img.width);
    let x1 = ((rect[2] * scale).ceil().max(0.0) as usize).min(img.width);
    let y0 = (((page_height_pt - rect[3]) * scale).floor().max(0.0) as usize).min(img.height);
    let y1 = (((page_height_pt - rect[1]) * scale).ceil().max(0.0) as usize).min(img.height);
    let mut count = 0usize;
    for y in y0..y1 {
        for x in x0..x1 {
            let offset = (y * img.width + x) * 3;
            if predicate((
                img.pixels[offset],
                img.pixels[offset + 1],
                img.pixels[offset + 2],
            )) {
                count += 1;
            }
        }
    }
    count
}

fn bbox_in_pdf_rect(
    img: &PpmImage,
    page_height_pt: f64,
    dpi: f64,
    rect: [f64; 4],
    predicate: impl Fn((u8, u8, u8)) -> bool,
) -> Option<(usize, usize, usize, usize)> {
    let scale = dpi / 72.0;
    let x0 = ((rect[0] * scale).floor().max(0.0) as usize).min(img.width);
    let x1 = ((rect[2] * scale).ceil().max(0.0) as usize).min(img.width);
    let y0 = (((page_height_pt - rect[3]) * scale).floor().max(0.0) as usize).min(img.height);
    let y1 = (((page_height_pt - rect[1]) * scale).ceil().max(0.0) as usize).min(img.height);
    let mut min_x = usize::MAX;
    let mut min_y = usize::MAX;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    let mut found = false;
    for y in y0..y1 {
        for x in x0..x1 {
            let offset = (y * img.width + x) * 3;
            if predicate((
                img.pixels[offset],
                img.pixels[offset + 1],
                img.pixels[offset + 2],
            )) {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
                found = true;
            }
        }
    }
    found.then_some((min_x, min_y, max_x, max_y))
}

fn composed_a4_rect(page_w: f64, page_h: f64, landscape: bool, rect: [f64; 4]) -> (f64, [f64; 4]) {
    let (sheet_w, sheet_h) = if landscape {
        (841.89, 595.28)
    } else {
        (595.28, 841.89)
    };
    let scale = (sheet_w / page_w).min(sheet_h / page_h);
    let ox = (sheet_w - page_w * scale) / 2.0;
    let oy = (sheet_h - page_h * scale) / 2.0;
    (
        sheet_h,
        [
            ox + rect[0] * scale,
            oy + rect[1] * scale,
            ox + rect[2] * scale,
            oy + rect[3] * scale,
        ],
    )
}

fn is_dark((r, g, b): (u8, u8, u8)) -> bool {
    r < 120 && g < 120 && b < 120
}

fn extract_gs_printed_text(pdf: &Path) -> Option<String> {
    let output = Command::new("gs")
        .args([
            "-q",
            "-dBATCH",
            "-dNOPAUSE",
            "-dSAFER",
            "-dPrinted=true",
            "-sDEVICE=txtwrite",
            "-sOutputFile=-",
        ])
        .arg(pdf)
        .output()
        .ok()?;
    assert!(
        output.status.success(),
        "gs txtwrite failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn extract_pdftotext(pdf: &Path) -> String {
    let output = Command::new(external_tool::tool_path(
        "PDFTOTEXT_PATH",
        "poppler",
        "pdftotext",
    ))
    .arg(pdf)
    .arg("-")
    .output()
    .unwrap();
    assert!(
        output.status.success(),
        "pdftotext failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn forms_print_auto_synthesizes_missing_and_need_appearances_honors_flags_and_masks_password() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });

    // 1. Printable Tx without /AP.
    let tx_missing = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Tx",
        "T" => Object::string_literal("tx_missing"),
        "V" => Object::string_literal("AutoTextValue"),
        "Rect" => vec![20.into(), 320.into(), 220.into(), 350.into()],
        "F" => 4,
    });
    // 2. Printable Tx with stale red /AP under /NeedAppearances true.
    let stale_ap = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 200.into(), 30.into()],
        },
        b"1 0 0 rg 0 0 200 30 re f".to_vec(),
    ));
    let tx_stale = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Tx",
        "T" => Object::string_literal("tx_stale"),
        "V" => Object::string_literal("FreshValue"),
        "Rect" => vec![20.into(), 280.into(), 220.into(), 310.into()],
        "F" => 4,
        "AP" => dictionary! { "N" => stale_ap },
    });
    // 3. Printable Password Tx without /AP: must print asterisks, never clear text.
    let tx_password = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Tx",
        "Ff" => 1 << 13,
        "T" => Object::string_literal("tx_pw"),
        "V" => Object::string_literal("ClearSecret"),
        "Rect" => vec![20.into(), 240.into(), 220.into(), 270.into()],
        "F" => 4,
    });
    // 4. Printable checked Btn without /AP.
    let btn_checked = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Btn",
        "T" => Object::string_literal("btn_chk"),
        "V" => "Yes",
        "Rect" => vec![20.into(), 200.into(), 44.into(), 224.into()],
        "F" => 4,
    });
    // 5. Printable Choice combo without /AP.
    let ch_combo = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Ch",
        "Ff" => 1 << 17,
        "T" => Object::string_literal("ch_combo"),
        "Opt" => vec![
            Object::Array(vec![Object::string_literal("us"), Object::string_literal("United States")]),
            Object::Array(vec![Object::string_literal("de"), Object::string_literal("Germany")]),
        ],
        "V" => Object::string_literal("us"),
        "Rect" => vec![20.into(), 160.into(), 220.into(), 190.into()],
        "F" => 4,
    });
    // 6. NoView | Print (F = 36): MUST print.
    let tx_noview_print = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Tx",
        "T" => Object::string_literal("tx_nvp"),
        "V" => Object::string_literal("PrintOnlyField"),
        "Rect" => vec![20.into(), 120.into(), 220.into(), 150.into()],
        "F" => 36,
    });
    // 7..10. Non-printed flags: Hidden (2), Hidden|Print (6), NoView (32), F=0.
    let tx_hidden = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
        "T" => Object::string_literal("tx_h"), "V" => Object::string_literal("MustNotPrintH"),
        "Rect" => vec![20.into(), 80.into(), 220.into(), 105.into()], "F" => 2,
    });
    let tx_hidden_print = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
        "T" => Object::string_literal("tx_hp"), "V" => Object::string_literal("MustNotPrintHP"),
        "Rect" => vec![20.into(), 50.into(), 220.into(), 75.into()], "F" => 6,
    });
    let tx_noview = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
        "T" => Object::string_literal("tx_nv"), "V" => Object::string_literal("MustNotPrintNV"),
        "Rect" => vec![20.into(), 25.into(), 220.into(), 45.into()], "F" => 32,
    });
    let tx_no_print = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
        "T" => Object::string_literal("tx_np"), "V" => Object::string_literal("MustNotPrint0"),
        "Rect" => vec![20.into(), 2.into(), 220.into(), 22.into()], "F" => 0,
    });

    let content = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 260.into(), 380.into()],
        "Contents" => content,
        "Annots" => vec![
            tx_missing.into(),
            tx_stale.into(),
            tx_password.into(),
            btn_checked.into(),
            ch_combo.into(),
            tx_noview_print.into(),
            tx_hidden.into(),
            tx_hidden_print.into(),
            tx_noview.into(),
            tx_no_print.into(),
        ],
    });
    doc.set_object(
        pages_id,
        dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
    );
    let acroform = doc.add_object(dictionary! {
        "Fields" => vec![
            tx_missing.into(), tx_stale.into(), tx_password.into(), btn_checked.into(),
            ch_combo.into(), tx_noview_print.into(), tx_hidden.into(), tx_hidden_print.into(),
            tx_noview.into(), tx_no_print.into(),
        ],
        "NeedAppearances" => true,
        "DR" => dictionary! { "Font" => dictionary! { "Helv" => font } },
        "DA" => Object::string_literal("/Helv 12 Tf 0 g"),
    });
    let catalog = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "AcroForm" => acroform,
    });
    doc.trailer.set("Root", catalog);

    let inp = save_temp_pdf("forms-auto-in", &mut doc);
    let original_bytes = std::fs::read(&inp).unwrap();
    let out_auto = temp_path("forms-auto-out", "pdf");
    let out_composed = temp_path("forms-composed-out", "pdf");

    // 1. Ordinary ("single auto") print.
    let res_auto = run_print_layout(&inp, &out_auto, "single", "auto");
    assert!(
        res_auto.is_ok(),
        "{}",
        String::from_utf8_lossy(&res_auto.error)
    );
    assert_eq!(
        std::fs::read(&inp).unwrap(),
        original_bytes,
        "Auto print must never modify the user's input file"
    );
    assert!(
        out_auto.exists(),
        "Auto print must write an incremental copy when form fields lack appearances or NeedAppearances is true"
    );
    let auto_doc = Document::load(&out_auto).unwrap();
    for id in [
        tx_missing,
        tx_stale,
        tx_password,
        btn_checked,
        ch_combo,
        tx_noview_print,
    ] {
        assert!(
            auto_doc.get_dictionary(id).unwrap().has(b"AP"),
            "Printable widget {id:?} must receive synthesized /AP in Auto print"
        );
    }
    for id in [tx_hidden, tx_hidden_print, tx_noview, tx_no_print] {
        assert!(
            !auto_doc.get_dictionary(id).unwrap().has(b"AP"),
            "Non-printed widget {id:?} must not gain an /AP in Auto print"
        );
    }

    // Ghostscript (-dPrinted=true) renders only stored /AP /N and honors print flags.
    if let Some(gs_auto) = render_gs_ppm(&out_auto, "144") {
        assert!(
            count_pixels_in_pdf_rect(&gs_auto, 380.0, 144.0, [20.0, 320.0, 220.0, 350.0], is_dark)
                > 50,
            "Auto print must paint Tx without /AP in gs -dPrinted=true"
        );
        assert_eq!(
            count_pixels_in_pdf_rect(&gs_auto, 380.0, 144.0, [20.0, 280.0, 220.0, 310.0], is_red),
            0,
            "Auto print under NeedAppearances true must replace stale red /AP"
        );
        assert!(
            count_pixels_in_pdf_rect(&gs_auto, 380.0, 144.0, [20.0, 280.0, 220.0, 310.0], is_dark)
                > 50,
            "Auto print under NeedAppearances true must paint FreshValue"
        );
        assert!(
            count_pixels_in_pdf_rect(&gs_auto, 380.0, 144.0, [20.0, 240.0, 220.0, 270.0], is_dark)
                > 30,
            "Auto print must paint masked password asterisks"
        );
        assert!(
            count_pixels_in_pdf_rect(&gs_auto, 380.0, 144.0, [20.0, 200.0, 44.0, 224.0], is_dark)
                > 30,
            "Auto print must paint checked Btn without /AP"
        );
        assert!(
            count_pixels_in_pdf_rect(&gs_auto, 380.0, 144.0, [20.0, 160.0, 220.0, 190.0], is_dark)
                > 50,
            "Auto print must paint Choice combo without /AP"
        );
        assert!(
            count_pixels_in_pdf_rect(&gs_auto, 380.0, 144.0, [20.0, 120.0, 220.0, 150.0], is_dark)
                > 50,
            "Auto print must paint NoView|Print (F=36) field"
        );
        for (label, rect) in [
            ("Hidden (2)", [20.0, 80.0, 220.0, 105.0]),
            ("Hidden|Print (6)", [20.0, 50.0, 220.0, 75.0]),
            ("NoView (32)", [20.0, 25.0, 220.0, 45.0]),
            ("F=0", [20.0, 2.0, 220.0, 22.0]),
        ] {
            assert_eq!(
                count_pixels_in_pdf_rect(&gs_auto, 380.0, 144.0, rect, is_non_white),
                0,
                "Auto print must leave {label} blank"
            );
        }
    }

    if let Some(auto_txt) = extract_gs_printed_text(&out_auto) {
        assert!(auto_txt.contains("AutoTextValue"), "got: {auto_txt:?}");
        assert!(auto_txt.contains("FreshValue"), "got: {auto_txt:?}");
        assert!(auto_txt.contains("United States"), "got: {auto_txt:?}");
        assert!(auto_txt.contains("PrintOnlyField"), "got: {auto_txt:?}");
        assert!(
            !auto_txt.contains("ClearSecret"),
            "Password plaintext leaked in Auto print: {auto_txt:?}"
        );
        assert!(
            auto_txt.contains("***********"),
            "Expected 11 masked password asterisks in Auto print: {auto_txt:?}"
        );
        for forbidden in [
            "MustNotPrintH",
            "MustNotPrintHP",
            "MustNotPrintNV",
            "MustNotPrint0",
        ] {
            assert!(
                !auto_txt.contains(forbidden),
                "Non-printed field {forbidden} leaked in Auto print: {auto_txt:?}"
            );
        }
    }

    // 2. Composed print must also honor /NeedAppearances true (replacing stale red /AP).
    let res_composed = run_print_layout(&inp, &out_composed, "single", "portrait");
    assert!(
        res_composed.is_ok(),
        "{}",
        String::from_utf8_lossy(&res_composed.error)
    );
    let img_composed = render_pdftoppm(&out_composed, "72");
    let (sheet_h, stale_sheet_rect) =
        composed_a4_rect(260.0, 380.0, false, [20.0, 280.0, 220.0, 310.0]);
    assert_eq!(
        count_pixels_in_pdf_rect(&img_composed, sheet_h, 72.0, stale_sheet_rect, is_red),
        0,
        "Composed print under NeedAppearances true must replace stale red /AP"
    );
    let comp_txt = extract_pdftotext(&out_composed);
    assert!(comp_txt.contains("AutoTextValue"), "got: {comp_txt:?}");
    assert!(comp_txt.contains("FreshValue"), "got: {comp_txt:?}");
    assert!(comp_txt.contains("United States"), "got: {comp_txt:?}");
    assert!(comp_txt.contains("PrintOnlyField"), "got: {comp_txt:?}");
    assert!(!comp_txt.contains("ClearSecret"), "got: {comp_txt:?}");
    assert!(comp_txt.contains("***********"), "got: {comp_txt:?}");
    for forbidden in [
        "MustNotPrintH",
        "MustNotPrintHP",
        "MustNotPrintNV",
        "MustNotPrint0",
    ] {
        assert!(
            !comp_txt.contains(forbidden),
            "Non-printed field {forbidden} leaked in Composed print: {comp_txt:?}"
        );
    }

    // 3. Without /NeedAppearances, a valid stored /AP stays completely untouched.
    let mut keep_doc = Document::with_version("1.7");
    let keep_pages = keep_doc.new_object_id();
    let keep_ap = keep_doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 100.into(), 30.into()],
        },
        b"0 0 1 rg 0 0 100 30 re f".to_vec(),
    ));
    let keep_tx = keep_doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Tx",
        "T" => Object::string_literal("keep"),
        "V" => Object::string_literal("ShouldNotReplaceValidAP"),
        "Rect" => vec![20.into(), 40.into(), 120.into(), 70.into()],
        "F" => 4,
        "AP" => dictionary! { "N" => keep_ap },
    });
    let keep_content = keep_doc.add_object(Stream::new(dictionary! {}, Vec::new()));
    let keep_page = keep_doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => keep_pages,
        "MediaBox" => vec![0.into(), 0.into(), 160.into(), 100.into()],
        "Contents" => keep_content,
        "Annots" => vec![keep_tx.into()],
    });
    keep_doc.set_object(
        keep_pages,
        dictionary! { "Type" => "Pages", "Kids" => vec![keep_page.into()], "Count" => 1 },
    );
    let keep_acro = keep_doc.add_object(dictionary! { "Fields" => vec![keep_tx.into()] });
    let keep_cat = keep_doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => keep_pages,
        "AcroForm" => keep_acro,
    });
    keep_doc.trailer.set("Root", keep_cat);
    let keep_inp = save_temp_pdf("forms-keep-in", &mut keep_doc);
    let keep_auto = temp_path("forms-keep-auto", "pdf");
    let keep_comp = temp_path("forms-keep-comp", "pdf");
    assert!(run_print_layout(&keep_inp, &keep_auto, "single", "auto").is_ok());
    assert!(
        !keep_auto.exists(),
        "Auto print must write no incremental revision when all widgets have valid /AP and NeedAppearances is false"
    );
    assert!(run_print_layout(&keep_inp, &keep_comp, "single", "portrait").is_ok());
    let keep_img = render_pdftoppm(&keep_comp, "72");
    let (keep_sheet_h, keep_sheet_rect) =
        composed_a4_rect(160.0, 100.0, false, [20.0, 40.0, 120.0, 70.0]);
    assert!(
        count_pixels_in_pdf_rect(&keep_img, keep_sheet_h, 72.0, keep_sheet_rect, is_blue) > 500,
        "Valid stored blue /AP must stay untouched when NeedAppearances is absent"
    );

    for path in [inp, out_auto, out_composed, keep_inp, keep_auto, keep_comp] {
        let _ = remove_file(path);
    }
}

#[test]
fn forms_print_composed_renders_choice_combo_and_list_fields() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });

    // 1. Combo box with [export, display] pairs (no /AP).
    let combo = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Ch",
        "Ff" => 1 << 17,
        "T" => Object::string_literal("country"),
        "Opt" => vec![
            Object::Array(vec![Object::string_literal("JP"), Object::string_literal("Japan Display")]),
            Object::Array(vec![Object::string_literal("FR"), Object::string_literal("France Display")]),
        ],
        "V" => Object::string_literal("FR"),
        "Rect" => vec![20.into(), 200.into(), 220.into(), 230.into()],
        "F" => 4,
    });
    // 2. Multi-select List box with /Opt, /V array, and /TI (no /AP).
    let list_box = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Ch",
        "Ff" => 1 << 21,
        "T" => Object::string_literal("items"),
        "Opt" => vec![
            Object::string_literal("AlphaRow"),
            Object::string_literal("BetaRow"),
            Object::string_literal("GammaRow"),
        ],
        "V" => vec![Object::string_literal("AlphaRow"), Object::string_literal("GammaRow")],
        "TI" => 0,
        "Rect" => vec![20.into(), 90.into(), 220.into(), 180.into()],
        "F" => 4,
    });
    // 3. Inherited /Parent combo with duplicate export values disambiguated by /I.
    let parent_choice = doc.add_object(dictionary! {
        "FT" => "Ch",
        "Ff" => 1 << 17,
        "T" => Object::string_literal("dup_parent"),
        "Opt" => vec![
            Object::Array(vec![Object::string_literal("same"), Object::string_literal("FirstDup")]),
            Object::Array(vec![Object::string_literal("same"), Object::string_literal("SecondDup")]),
        ],
        "V" => Object::string_literal("same"),
        "I" => vec![1.into()],
    });
    let inherited_kid = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "Parent" => parent_choice,
        "Opt" => Object::Null,
        "Rect" => vec![20.into(), 40.into(), 220.into(), 70.into()],
        "F" => 4,
    });

    let content = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 260.into(), 280.into()],
        "Contents" => content,
        "Annots" => vec![combo.into(), list_box.into(), inherited_kid.into()],
    });
    doc.set_object(
        pages_id,
        dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
    );
    let acroform = doc.add_object(dictionary! {
        "Fields" => vec![combo.into(), list_box.into(), parent_choice.into()],
        "DR" => dictionary! { "Font" => dictionary! { "Helv" => font } },
        "DA" => Object::string_literal("/Helv 12 Tf 0 g"),
    });
    let catalog = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "AcroForm" => acroform,
    });
    doc.trailer.set("Root", catalog);

    let inp = save_temp_pdf("forms-ch-in", &mut doc);
    let out = temp_path("forms-ch-out", "pdf");
    let res = run_print_layout(&inp, &out, "single", "portrait");
    assert!(res.is_ok(), "{}", String::from_utf8_lossy(&res.error));
    let report: serde_json::Value = serde_json::from_slice(&res.data).unwrap();
    assert_eq!(
        report["omittedAnnotationCount"], 0,
        "Choice fields must not be omitted in composed print: {report}"
    );

    let img = render_pdftoppm(&out, "72");
    let (sheet_h, combo_rect) = composed_a4_rect(260.0, 280.0, false, [20.0, 200.0, 220.0, 230.0]);
    let (_, list_rect) = composed_a4_rect(260.0, 280.0, false, [20.0, 90.0, 220.0, 180.0]);
    let (_, inherited_rect) = composed_a4_rect(260.0, 280.0, false, [20.0, 40.0, 220.0, 70.0]);
    assert!(
        count_pixels_in_pdf_rect(&img, sheet_h, 72.0, combo_rect, is_dark) > 50,
        "Combo field must render dark glyphs in composed print"
    );
    assert!(
        count_pixels_in_pdf_rect(&img, sheet_h, 72.0, list_rect, is_dark) > 100,
        "List box must render dark glyphs in composed print"
    );
    // Selected list rows use the blue highlight colour (0.60, 0.76, 0.85).
    let is_list_highlight = |(r, _g, b): (u8, u8, u8)| b > 190 && r < 180 && b > r + 30;
    assert!(
        count_pixels_in_pdf_rect(&img, sheet_h, 72.0, list_rect, is_list_highlight) > 500,
        "Selected list rows must render highlight background"
    );
    assert!(
        count_pixels_in_pdf_rect(&img, sheet_h, 72.0, inherited_rect, is_dark) > 50,
        "Inherited Choice field with /I disambiguation must render dark glyphs"
    );

    let extracted = extract_pdftotext(&out);
    assert!(
        extracted.contains("France Display"),
        "Expected combo display value, got: {extracted:?}"
    );
    assert!(
        !extracted.contains("FR"),
        "Export value must not replace display label: {extracted:?}"
    );
    assert!(
        extracted.contains("AlphaRow")
            && extracted.contains("BetaRow")
            && extracted.contains("GammaRow"),
        "Expected list rows in pdftotext, got: {extracted:?}"
    );
    assert!(
        extracted.contains("SecondDup"),
        "Expected /I-disambiguated display label, got: {extracted:?}"
    );

    let _ = remove_file(inp);
    let _ = remove_file(out);
}

#[test]
fn forms_print_mk_rotation_rotates_text_and_button_widgets() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });

    // Tall narrow Tx field with /MK /R 90 and red underlined border (/BS /S /U).
    // Without /MK /R 90, text crams horizontally into 24pt width and underline sits at bottom.
    // With /MK /R 90, text runs vertically across 140pt height and underline sits along right edge.
    let tx_rot90 = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Tx",
        "T" => Object::string_literal("tx_rot90"),
        "V" => Object::string_literal("ROTATED TEXT"),
        "Rect" => vec![20.into(), 20.into(), 48.into(), 180.into()],
        "MK" => dictionary! { "R" => 90, "BC" => vec![1.into(), 0.into(), 0.into()] },
        "BS" => dictionary! { "S" => "U", "W" => 2 },
        "F" => 4,
    });

    // Four identical borderless checkboxes rotated 0, 90, 180, 270 degrees CCW.
    // The asymmetric checkmark leaves a distinct empty quadrant at each rotation.
    let btn_r0 = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Widget", "FT" => "Btn",
        "T" => Object::string_literal("b0"), "V" => "Yes", "F" => 4,
        "Rect" => vec![80.into(), 110.into(), 140.into(), 170.into()],
        "MK" => dictionary! { "R" => 0, "BC" => Vec::<Object>::new() },
    });
    let btn_r90 = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Widget", "FT" => "Btn",
        "T" => Object::string_literal("b90"), "V" => "Yes", "F" => 4,
        "Rect" => vec![160.into(), 110.into(), 220.into(), 170.into()],
        "MK" => dictionary! { "R" => 90, "BC" => Vec::<Object>::new() },
    });
    let btn_r180 = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Widget", "FT" => "Btn",
        "T" => Object::string_literal("b180"), "V" => "Yes", "F" => 4,
        "Rect" => vec![80.into(), 30.into(), 140.into(), 90.into()],
        "MK" => dictionary! { "R" => 180, "BC" => Vec::<Object>::new() },
    });
    let btn_r270 = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Widget", "FT" => "Btn",
        "T" => Object::string_literal("b270"), "V" => "Yes", "F" => 4,
        "Rect" => vec![160.into(), 30.into(), 220.into(), 90.into()],
        "MK" => dictionary! { "R" => 270, "BC" => Vec::<Object>::new() },
    });

    let content = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 240.into(), 200.into()],
        "Contents" => content,
        "Annots" => vec![
            tx_rot90.into(),
            btn_r0.into(),
            btn_r90.into(),
            btn_r180.into(),
            btn_r270.into(),
        ],
    });
    doc.set_object(
        pages_id,
        dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
    );
    let acroform = doc.add_object(dictionary! {
        "Fields" => vec![tx_rot90.into(), btn_r0.into(), btn_r90.into(), btn_r180.into(), btn_r270.into()],
        "DR" => dictionary! { "Font" => dictionary! { "Helv" => font } },
        "DA" => Object::string_literal("/Helv 14 Tf 0 g"),
    });
    let catalog = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "AcroForm" => acroform,
    });
    doc.trailer.set("Root", catalog);

    let inp = save_temp_pdf("forms-rot-in", &mut doc);
    let out_comp = temp_path("forms-rot-comp", "pdf");
    let out_auto = temp_path("forms-rot-auto", "pdf");

    for (mode_label, out_path, orient, is_composed) in [
        ("composed", &out_comp, "landscape", true),
        ("auto", &out_auto, "auto", false),
    ] {
        let res = run_print_layout(&inp, out_path, "single", orient);
        assert!(
            res.is_ok(),
            "{mode_label}: {}",
            String::from_utf8_lossy(&res.error)
        );
        assert!(out_path.exists(), "{mode_label}: output PDF must exist");
        let (dpi, img) = if is_composed {
            (72.0, render_pdftoppm(out_path, "72"))
        } else if let Some(gs_img) = render_gs_ppm(out_path, "144") {
            (144.0, gs_img)
        } else {
            (144.0, render_pdftoppm(out_path, "144"))
        };
        let map_rect = |rect: [f64; 4]| -> (f64, [f64; 4]) {
            if is_composed {
                composed_a4_rect(240.0, 200.0, true, rect)
            } else {
                (200.0, rect)
            }
        };

        // Tx with /MK /R 90 in tall narrow box: dark text ink must span vertically (height > 2 * width).
        let (page_h, tx_rect) = map_rect([20.0, 20.0, 48.0, 180.0]);
        let tx_bbox = bbox_in_pdf_rect(&img, page_h, dpi, tx_rect, is_dark)
            .expect("Tx /MK /R 90 must draw dark text");
        let tx_w = tx_bbox.2 - tx_bbox.0 + 1;
        let tx_h = tx_bbox.3 - tx_bbox.1 + 1;
        assert!(
            tx_h > tx_w * 2 && tx_h > 100,
            "{mode_label}: Tx /MK /R 90 text must run vertically, got bbox {tx_bbox:?} ({tx_w}x{tx_h})"
        );
        // Red underlined border under /MK /R 90 must run vertically along the right edge.
        let ul_bbox = bbox_in_pdf_rect(&img, page_h, dpi, tx_rect, is_red)
            .expect("Tx /BS /U with /MK /R 90 must draw red underline");
        let ul_w = ul_bbox.2 - ul_bbox.0 + 1;
        let ul_h = ul_bbox.3 - ul_bbox.1 + 1;
        assert!(
            ul_h > ul_w * 5,
            "{mode_label}: Underlined border under /MK /R 90 must run vertically, got bbox {ul_bbox:?} ({ul_w}x{ul_h})"
        );

        // Checkmark quadrants (PDF coordinates, inset slightly from center to avoid center stroke bleed).
        let check_quads = |rect: [f64; 4]| {
            let mx = (rect[0] + rect[2]) / 2.0;
            let my = (rect[1] + rect[3]) / 2.0;
            let margin = 4.0;
            let count = |sub: [f64; 4]| {
                let (h, mapped) = map_rect(sub);
                count_pixels_in_pdf_rect(&img, h, dpi, mapped, is_dark)
            };
            let tl = count([rect[0], my + margin, mx - margin, rect[3]]);
            let tr = count([mx + margin, my + margin, rect[2], rect[3]]);
            let bl = count([rect[0], rect[1], mx - margin, my - margin]);
            let br = count([mx + margin, rect[1], rect[2], my - margin]);
            (tl, tr, bl, br)
        };

        let (tl0, tr0, bl0, _br0) = check_quads([80.0, 110.0, 140.0, 170.0]);
        assert!(
            tl0 == 0 && tr0 > 40 && bl0 > 40,
            "{mode_label}: R=0 checkmark quadrants unexpected: tl={tl0} tr={tr0} bl={bl0}"
        );
        let (tl90, _tr90, bl90, br90) = check_quads([160.0, 110.0, 220.0, 170.0]);
        assert!(
            bl90 == 0 && tl90 > 40 && br90 > 40,
            "{mode_label}: R=90 checkmark must rotate 90 CCW: tl={tl90} bl={bl90} br={br90}"
        );
        let (_tl180, tr180, bl180, br180) = check_quads([80.0, 30.0, 140.0, 90.0]);
        assert!(
            br180 == 0 && bl180 > 40 && tr180 > 40,
            "{mode_label}: R=180 checkmark must rotate 180: tr={tr180} bl={bl180} br={br180}"
        );
        let (tl270, tr270, _bl270, br270) = check_quads([160.0, 30.0, 220.0, 90.0]);
        assert!(
            tr270 == 0 && br270 > 40 && tl270 > 40,
            "{mode_label}: R=270 checkmark must rotate 270 CCW: tl={tl270} tr={tr270} br={br270}"
        );
    }

    for path in [inp, out_comp, out_auto] {
        let _ = remove_file(path);
    }
}
