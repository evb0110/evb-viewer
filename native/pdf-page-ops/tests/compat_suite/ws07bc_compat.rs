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
fn l38_l39_l40_l43_markups_widgets_rect_and_dangling_flags() {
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

    // 2. L-40: null means no annotations, and a reference to a missing object
    // is null by the PDF standard, so both print as a page without annotations.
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
    assert!(res.is_ok(), "{}", String::from_utf8_lossy(&res.error));
    let report: serde_json::Value = serde_json::from_slice(&res.data).unwrap();
    assert_eq!(report["omittedAnnotationCount"], 0);
    assert_eq!(Document::load(&out_dangling).unwrap().get_pages().len(), 1);
    let _ = remove_file(in_dangling);
    let _ = remove_file(out_dangling);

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
    let ch_no_ap = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Ch",
        "T" => Object::string_literal("combo"),
        "V" => Object::string_literal("Choice A"),
        "Rect" => vec![60.into(), 40.into(), 140.into(), 60.into()],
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
            ch_no_ap.into(),
        ],
    });
    doc.set_object(
        pages_id,
        dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
    );
    let acroform = doc.add_object(dictionary! {
        "Fields" => vec![tx_widget.into(), chk_no_as.into(), ch_no_ap.into()],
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
    assert_eq!(report["omittedAnnotationCount"], 0);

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
        extracted.lines().any(|line| line.trim() == "Choice A"),
        "Expected the combo box value in pdftotext, got: {extracted:?}"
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

    // Password Tx widget masks characters with '*'.
    let pw_widget = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Tx",
        "Ff" => 1 << 13, // Password
        "T" => Object::string_literal("secret"),
        "V" => Object::string_literal("TopSecret"),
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

    // Add 35 unsupported Choice widgets to verify sample is capped at 32 while total is accurate.
    let mut annots: Vec<Object> = vec![
        radio_kid1.into(),
        radio_kid2.into(),
        amb_kid1.into(),
        amb_kid2.into(),
        pw_widget.into(),
        transparent_hl.into(),
    ];
    for i in 0..35 {
        let ch = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "FT" => "Ch",
            "T" => Object::string_literal(format!("ch_{i}")),
            "Rect" => vec![10.into(), 10.into(), 30.into(), 25.into()],
            "F" => 4,
        });
        annots.push(ch.into());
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
    // The two ambiguous buttons keep their frames. Only unsupported choices are omitted.
    assert_eq!(report["omittedAnnotationCount"], 35);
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

    // Duplicate exports can't select two independent buttons, even without /AP.
    doc.get_dictionary_mut(radio_parent).unwrap().set(
        "Opt",
        vec![
            Object::string_literal("OptionB"),
            Object::string_literal("OptionB"),
        ],
    );
    // The other group has ambiguous stored states. Neither group can be marked.
    let dot = doc.add_object(Stream::new(
        dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 20.into(), 20.into()] },
        b"0 0 20 20 re f".to_vec(),
    ));
    for id in [amb_kid1, amb_kid2] {
        doc.get_dictionary_mut(id).unwrap().set(
            "AP",
            dictionary! { "N" => dictionary! { "Yes" => dot, "Off" => dot } },
        );
    }
    doc.save(&inp).unwrap();
    let duplicate = temp_path("l38-duplicates", "pdf");
    let res = run_print_layout(&inp, &duplicate, "single", "landscape");
    let report: serde_json::Value = serde_json::from_slice(&res.data).unwrap();
    assert_eq!(report["omittedAnnotationCount"], 35);
    assert_eq!(report["warnings"][0]["reason"], "ambiguous-widget-state");
    assert_eq!(report["warnings"][3]["reason"], "ambiguous-widget-state");
    let image = render_pdftoppm(&duplicate, "72");
    let shade = |x| image.pixels[(image.height / 6 * image.width + x) * 3];
    for center in [30, 60, 100, 130] {
        assert!(shade(center * image.width / 240) > 220);
        assert!(shade((center - 10) * image.width / 240 + 2) < 32);
    }
    let _ = remove_file(duplicate);
    let _ = remove_file(inp);
    let _ = remove_file(out);
}
