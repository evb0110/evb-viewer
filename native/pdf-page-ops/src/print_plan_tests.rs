use super::*;

fn output(mut doc: Document, request: &str) -> (u32, serde_json::Value, Option<Document>) {
    let mut data = Vec::new();
    doc.save_to(&mut data).unwrap();
    let mut bytes = Vec::new();
    let (count, wrote, report) = print_layout_to_source(
        data.as_slice(),
        data.len() as u64,
        &[],
        request.as_bytes(),
        None,
        |_| unreachable!(),
        &mut bytes,
    )
    .unwrap();
    (
        count,
        serde_json::from_slice(&report).unwrap(),
        wrote.then(|| Document::load_mem(&bytes).unwrap()),
    )
}

fn contents(doc: &Document, number: u32) -> String {
    String::from_utf8(doc.get_page_content(doc.get_pages()[&number])).unwrap()
}

#[test]
fn legacy_empty_means_all() {
    let left = "q 1.0588 0 0 1.0588 0 0 cm /P0 Do Q";
    let cover = "q 1.0588 0 0 1.0588 648 0 cm /P0 Do Q";
    let pair = "q 1.0588 0 0 1.0588 0 0 cm /P0 Do Q\nq 1.0588 0 0 1.0588 648 0 cm /P1 Do Q";
    for (mode, n, expected) in [
        ("facing", 3, vec![pair, left]),
        ("facing", 4, vec![pair, pair]),
        ("facing-first-single", 3, vec![cover, pair]),
        ("facing-first-single", 4, vec![cover, pair, left]),
    ] {
        let (count, _, pdf) = output(
            page_document(&vec![(letter(), 0); n]),
            &format!("{mode} auto"),
        );
        let doc = pdf.unwrap();
        assert_eq!(count as usize, expected.len());
        assert_eq!(sheet_sizes(&doc), vec![PAIR_SHEET; expected.len()]);
        for (i, stream) in expected.iter().enumerate() {
            assert_eq!(contents(&doc, i as u32 + 1).trim(), *stream);
        }
    }
}

#[test]
fn natural_letter_pair() {
    let (_, _, pdf) = output(
        page_document(&[(letter(), 0); 2]),
        r#"{"choice":"all","viewMode":"facing","direction":"ltr","orientation":"auto","target":"natural"}"#,
    );
    assert_eq!(sheet_sizes(&pdf.unwrap()), [(1224, 792)]);
}

fn request() -> serde_json::Value {
    serde_json::json!({"choice":{"pages":[2,5,7,8]},"viewMode":"facing-first-single","direction":"rtl","orientation":"auto","target":"natural"})
}

fn mixed() -> Document {
    let mut pages = [(letter(), 0); 8];
    pages[4].1 = 90;
    pages[6] = (
        PdfRect {
            x1: 0.,
            y1: 0.,
            x2: 420.,
            y2: 595.,
        },
        270,
    );
    let mut doc = page_document(&pages);
    let id = doc.get_pages()[&7];
    let page = doc.get_dictionary_mut(id).unwrap();
    page.set(
        "CropBox",
        Object::Array([10, 20, 210, 320].map(Object::Integer).to_vec()),
    );
    page.set("UserUnit", Object::Integer(2));
    doc
}

#[test]
fn sparse_cover_preview_matches_reopened_output() {
    let mut plan = request();
    let (count, _, pdf) = output(mixed(), &plan.to_string());
    let doc = pdf.unwrap();
    assert_eq!(count, 3);
    assert_eq!(sheet_sizes(&doc), [(612, 792), (1392, 612), (612, 792)]);
    for (n, expected) in [(1, vec![2]), (2, vec![7, 5]), (3, vec![8])] {
        plan["previewPage"] = n.into();
        let (total, preview, bytes) = output(mixed(), &plan.to_string());
        assert!(bytes.is_none());
        assert_eq!(total, 3);
        let slots = preview["placements"].as_array().unwrap();
        let size = sheet_sizes(&doc)[n as usize - 1];
        assert_eq!(preview["width"], size.0 as f64);
        assert_eq!(preview["height"], size.1 as f64);
        assert_eq!(
            slots
                .iter()
                .map(|p| p["page"].as_u64().unwrap())
                .collect::<Vec<_>>(),
            expected
        );
        let stream = contents(&doc, n);
        for (index, slot) in slots.iter().enumerate() {
            let matrix: [f64; 6] = serde_json::from_value(slot["matrix"].clone()).unwrap();
            assert!(stream.contains(&format!("{} cm /P{index} Do", format_operands(&matrix))));
        }
        if n == 2 {
            assert_eq!(
                slots[0]["formMatrix"],
                serde_json::json!([2., 0., 0., 2., -20., -40.])
            );
            assert_eq!(
                slots[0]["matrix"],
                serde_json::json!([0., 1., -1., 0., 600., 212.])
            );
            assert_eq!(
                slots[1]["matrix"],
                serde_json::json!([0., -1., 1., 0., 600., 612.])
            );
        }
    }
}

#[test]
fn fixed_lone_cover_is_centered_and_never_enlarged() {
    let mut plan = request();
    plan["choice"] = serde_json::json!({"pages":[2]});
    plan["target"] = serde_json::json!({"fixed":{"width":800,"height":1000}});
    plan["previewPage"] = 1.into();
    for (orientation, x, y) in [
        ("portrait", 94., 104.),
        ("landscape", 194., 4.),
        ("auto", 94., 104.),
    ] {
        plan["orientation"] = orientation.into();
        let (total, data, _) = output(mixed(), &plan.to_string());
        assert_eq!(total, 1);
        assert_eq!(
            data["placements"][0]["matrix"],
            serde_json::json!([1., 0., 0., 1., x, y])
        );
    }
    plan["viewMode"] = "single".into();
    plan["target"] = serde_json::json!({"fixed":{"width":306,"height":396}});
    let (_, data, _) = output(mixed(), &plan.to_string());
    assert_eq!(
        data["placements"][0]["matrix"],
        serde_json::json!([0.5, 0., 0., 0.5, 0., 0.])
    );
}

#[test]
fn invalid_requests_fail_without_writing() {
    let mut data = Vec::new();
    mixed().save_to(&mut data).unwrap();
    let reject = |plan: serde_json::Value, pages: &[u32]| {
        let mut sink = Vec::new();
        assert!(print_layout_to_source(
            data.as_slice(),
            data.len() as u64,
            pages,
            plan.to_string().as_bytes(),
            None,
            |_| unreachable!(),
            &mut sink
        )
        .is_err());
        assert!(sink.is_empty());
    };
    for pages in [vec![], vec![1, 1], vec![2, 1], vec![0], vec![9]] {
        let mut plan = request();
        plan["choice"]["pages"] = pages.into();
        reject(plan, &[]);
    }
    reject(request(), &[1]);
    for (key, value) in [("previewPage", 0), ("previewPage", 4), ("unknown", 1)] {
        let mut plan = request();
        plan[key] = value.into();
        reject(plan, &[]);
    }
}

#[test]
fn a_pair_from_top_to_bottom_fills_a_natural_sheet() {
    let mut plan = request();
    plan["direction"] = "ttb".into();
    plan["viewMode"] = "facing".into();
    plan["choice"] = "all".into();
    plan["target"] = "natural".into();
    let plan: ExportPlan = serde_json::from_value(plan).unwrap();
    // The lower page is turned: as wide as the upper one is tall.
    let doc = page_document(&[(letter(), 0), (letter(), 90), (letter(), 0)]);
    let pages = doc.get_pages();
    let view = DocumentWithSpellings::new(&doc, None);
    let sheet = |number| {
        let (_, data) = plan
            .preview(3, number, |n| page_geometry(&view, pages[&n], n))
            .unwrap();
        serde_json::from_slice::<serde_json::Value>(&data).unwrap()
    };
    let pair = sheet(1);
    assert_eq!(pair["width"], 792.);
    assert_eq!(pair["height"], 792. + 612.);
    assert_eq!(pair["placements"][0]["matrix"][4], 90.);
    assert_eq!(pair["placements"][0]["matrix"][5], 612.);
    assert_eq!(sheet(2)["height"], 792.);
}

#[test]
fn last_group_of_four_billion_pages() {
    let mut plan = request();
    plan["choice"] = "all".into();
    let plan: ExportPlan = serde_json::from_value(plan).unwrap();
    let doc = page_document(&[(letter(), 0)]);
    let id = doc.get_pages()[&1];
    let view = DocumentWithSpellings::new(&doc, None);
    let (count, data) = plan
        .preview(4_000_000_000, 2_000_000_001, |n| {
            assert_eq!(n, 4_000_000_000);
            page_geometry(&view, id, n)
        })
        .unwrap();
    assert_eq!(count, 2_000_000_001);
    let result: serde_json::Value = serde_json::from_slice(&data).unwrap();
    assert_eq!(result["placements"][0]["page"], 4_000_000_000u32);
}

#[test]
fn omitted_mark_keeps_original_page_number() {
    let mut doc = mixed();
    let page = doc.get_pages()[&7];
    let annotation = doc.add_object(dictionary! {
        "Type"=>"Annot","Subtype"=>"Stamp","F"=>4,
        "Rect"=>vec![20.into(),30.into(),50.into(),60.into()]
    });
    doc.get_dictionary_mut(page)
        .unwrap()
        .set("Annots", vec![Object::Reference(annotation)]);
    let (_, report, _) = output(doc, &request().to_string());
    assert_eq!(report["omittedAnnotationCount"], 1);
    assert_eq!(report["warnings"][0]["pageNumber"], 7);
}

#[test]
fn reduced_pair_retains_preview_precision() {
    let mut plan = request();
    plan["target"] = serde_json::json!({"fixed":{"width":595.28,"height":841.89}});
    let (_, _, pdf) = output(mixed(), &plan.to_string());
    let doc = pdf.unwrap();
    assert_eq!(sheet_sizes(&doc)[1], (842, 595));
    plan["previewPage"] = 2.into();
    let (_, preview, _) = output(mixed(), &plan.to_string());
    let stream = contents(&doc, 2);
    let matrix = stream
        .split_whitespace()
        .skip(1)
        .take(6)
        .map(|s| s.parse::<f64>().unwrap())
        .collect::<Vec<_>>();
    let expected: Vec<f64> =
        serde_json::from_value(preview["placements"][0]["matrix"].clone()).unwrap();
    for (a, b) in matrix.iter().zip(expected) {
        assert!((a - b).abs() < 1e-10);
    }
}

#[test]
fn rendered_preview_writes_only_the_resolved_group() {
    let marked = || {
        let mut doc = mixed();
        let id = doc.get_pages()[&7];
        let ap = doc.add_object(Stream::new(
            dictionary! {"BBox"=>vec![0.into(),0.into(),50.into(),50.into()]},
            b"1 0 0 rg 0 0 50 50 re f".to_vec(),
        ));
        let mark=doc.add_object(dictionary!{"Subtype"=>"FreeText","F"=>36,"Rect"=>vec![20.into(),40.into(),70.into(),90.into()],"AP"=>dictionary!{"N"=>ap}});
        doc.get_dictionary_mut(id)
            .unwrap()
            .set("Annots", vec![Object::Reference(mark)]);
        doc
    };

    let mut plan = request();
    let (_, _, full) = output(marked(), &plan.to_string());
    let full = full.unwrap();
    plan["renderPreview"] = true.into();
    for number in [1, 2, 3] {
        plan["previewPage"] = number.into();
        let (count, data, preview) = output(marked(), &plan.to_string());
        let preview = preview.unwrap();
        assert_eq!(count, 1);
        assert_eq!(data["preview"]["outputCount"], 3);
        assert_eq!(data["preview"]["number"], number);
        assert_eq!(
            sheet_sizes(&preview),
            [sheet_sizes(&full)[number as usize - 1]]
        );
        assert_eq!(contents(&preview, 1), contents(&full, number));
        if number == 2 {
            assert_eq!(contents(&preview, 1).matches(" Do").count(), 3);
            assert_eq!(data["preview"]["placements"][0]["page"], 7);
            assert_eq!(data["preview"]["placements"][1]["page"], 5);
        }
    }
}

#[test]
fn legacy_counts_agree_with_written_pages() {
    for (mode, counts) in [
        ("single", [1, 2, 3, 4, 5, 6]),
        ("facing", [1, 1, 2, 2, 3, 3]),
        ("facing-first-single", [1, 2, 2, 3, 3, 4]),
    ] {
        for (index, expected) in counts.into_iter().enumerate() {
            let (count, _, doc) = output(
                page_document(&vec![(letter(), 0); index + 1]),
                &format!("{mode} portrait"),
            );
            assert_eq!(count, expected);
            assert_eq!(doc.unwrap().get_pages().len(), expected as usize);
        }
    }
}

#[test]
fn local_preview_of_second_sheet_does_not_pair_the_cover_again() {
    let mut plan = request();
    plan["choice"] = "all".into();
    plan["sheet"] = serde_json::json!([[1, 0], 3]);
    plan["previewPage"] = 2.into();
    plan["renderPreview"] = true.into();
    let (count, data, pdf) = output(page_document(&[(letter(), 0); 2]), &plan.to_string());
    assert_eq!(count, 1);
    assert_eq!(sheet_sizes(&pdf.unwrap()), [(1224, 792)]);
    assert_eq!(data["preview"]["outputCount"], 3);
    assert_eq!(data["preview"]["placements"][0]["page"], 2);
    assert_eq!(data["preview"]["placements"][1]["page"], 1);
}

#[test]
fn local_preview_rejects_out_of_bounds_slots() {
    let mut data = Vec::new();
    mixed().save_to(&mut data).unwrap();
    let error = print_layout_to_source(
        data.as_slice(),
        data.len() as u64,
        &[],
        br#"{"choice":"all","viewMode":"facing","direction":"rtl","orientation":"auto","target":"natural","renderPreview":true,"previewPage":1,"sheet":[[4,2],2]}"#,
        None,
        |_| unreachable!(),
        &mut Vec::new(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("slots"), "{error}");
}

#[test]
fn compose_load_policy_scales_with_memory_mb() {
    assert_eq!(compose_load_policy(Some(64)).max_encoded_bytes(), 16 << 20);
    assert_eq!(
        compose_load_policy(Some(4096)).max_encoded_bytes(),
        1024 << 20
    );
    let mut data = Vec::new();
    mixed().save_to(&mut data).unwrap();
    let error = print_layout_to_source(
        data.as_slice(),
        data.len() as u64,
        &[],
        b"facing auto",
        Some(0),
        |_| unreachable!(),
        &mut Vec::new(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("available memory"), "{error}");
}
