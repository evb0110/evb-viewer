use super::*;

fn page() -> PageBox {
    PageBox {
        view_box: [10., 20., 210., 120.],
        rotation: 0,
        user_unit: 2.,
    }
}

#[test]
fn cropped_markers_follow_intrinsic_rotation() {
    for (rotation, expected) in [
        (0, [0.1, 0.2, 0.4, 0.1]),
        (90, [0.7, 0.1, 0.1, 0.4]),
        (180, [0.5, 0.7, 0.4, 0.1]),
        (270, [0.2, 0.5, 0.1, 0.4]),
    ] {
        let q = [30., 100., 110., 100., 30., 90., 110., 90.];
        let (bounds, _) = geometry::markers(PageBox { rotation, ..page() }, &[q]).unwrap();
        let rect = json!(bounds);
        for (field, value) in ["left", "top", "width", "height"].iter().zip(expected) {
            assert!((rect[field].as_f64().unwrap() - value).abs() < 1e-10);
        }
    }
}

#[test]
fn save_codes_preserve_the_publication_failure() {
    use std::io::ErrorKind;
    for (kind, code) in [
        (ErrorKind::ResourceBusy, "file-busy"),
        (ErrorKind::PermissionDenied, "permission-denied"),
        (ErrorKind::StorageFull, "disk-full"),
        (ErrorKind::ReadOnlyFilesystem, "permission-denied"),
    ] {
        let refused = StoreError::publication(StoreError::Io(kind.into()), Some(false), None);
        assert_eq!(store_error(refused).code, code);
    }
    let uncertain = StoreError::publication(
        StoreError::Io(ErrorKind::PermissionDenied.into()),
        None,
        None,
    );
    assert_eq!(store_error(uncertain).code, "publication");
    let lost = store_error(StoreError::Uncertain("lost track".into()));
    assert_eq!(
        lost.user_reason,
        Some(crate::engine::UserReason::ChangeUncertain)
    );
    assert_eq!(
        store_error(StoreError::Refused("kept".into())).user_reason,
        None
    );
}

/// The disk of the document can have room then, so the advice to save on another disk is wrong.
#[test]
fn a_full_disk_under_the_store_names_the_folder_of_the_app() {
    use store::drill::testing as hooks;
    let root = store::testing::scratch("full-store");
    let file = root.join("Book.pdf");
    std::fs::write(&file, ORIGINAL).unwrap();
    let store = Store::open(&root.join("store")).unwrap();
    let create = || {
        let name = Name::File("Book.pdf");
        DocumentDirectory::create(&store, name, None, Init::Destination(&file))
    };
    let edit = || Mutation::new(Change::Append(b"% an edit\n"));
    let mut document = create().unwrap();
    document.mutate(None, edit()).unwrap();
    let expected = document.state().current.map(|current| current.id);
    let full = || hooks::on("commit", || Err(std::io::ErrorKind::StorageFull.into()));
    let mut refusals = Vec::new();
    full();
    refusals.push(document.mutate(expected, edit()).unwrap_err());
    full();
    let drafts = document.set_drafts(expected, Some(json!({})), DraftGuard::default());
    refusals.push(drafts.unwrap_err());
    full();
    let save = document.save(SaveOptions {
        expected,
        ..Default::default()
    });
    refusals.push(save.unwrap_err());
    // The disk fills up while the edit goes into the working copy, on its own and inside a Save.
    let full_append = || {
        hooks::on(
            "s2-appended",
            || Err(std::io::ErrorKind::StorageFull.into()),
        )
    };
    full_append();
    refusals.push(document.mutate(expected, edit()).unwrap_err());
    full_append();
    let save = document.save(SaveOptions {
        expected,
        commit: Some(edit()),
        ..Default::default()
    });
    refusals.push(save.unwrap_err());
    full();
    refusals.push(create().map(drop).unwrap_err());
    hooks::clear();
    for refused in refusals {
        let error = store_error(refused);
        let folder = store.root().into();
        assert_eq!(
            error.user_reason,
            Some(crate::engine::UserReason::AppDiskFull(folder)),
            "{error}"
        );
    }
    assert_eq!(std::fs::read(&file).unwrap(), ORIGINAL);
}

#[test]
fn unlocated_engine_disk_full_does_not_name_a_volume() {
    let folder = std::env::temp_dir();
    #[cfg(unix)]
    let full = [libc::ENOSPC, libc::EDQUOT];
    #[cfg(windows)]
    let full = [112, 1295];
    for number in full {
        let refused = Error::new("io", std::io::Error::from_raw_os_error(number));
        let error = name_full_disk(refused, &folder, 0);
        assert_eq!(error.code, "disk-full");
        assert_eq!(error.user_reason, None);
    }
    // A broken annotation on a nearly full disk keeps its own error.
    for failed in [
        Error::new("invalid-request", "a broken annotation"),
        Error::new("io", std::io::Error::from_raw_os_error(2)),
    ] {
        assert_eq!(name_full_disk(failed.clone(), &folder, 0), failed);
        let short = name_full_disk(failed.clone(), &folder, u64::MAX);
        assert_eq!((&short.code, &short.user_reason), (&failed.code, &None));
        assert!(short.message.starts_with(&failed.message));
        assert!(short.message.contains("short of space"));
    }
}

#[test]
fn a_sharing_violation_after_staging_is_identified_only_if_the_original_remains() {
    let root = store::testing::scratch("held-after-staging");
    let path = root.join("target.pdf");
    std::fs::write(&path, ORIGINAL).unwrap();
    let baseline = store::witness::path_fact(&path).unwrap();
    let refused = || {
        let cause = StoreError::Io(std::io::ErrorKind::ResourceBusy.into());
        save_error(
            StoreError::publication(cause, None, None),
            Some(&path),
            baseline.as_deref(),
        )
    };
    let held = refused();
    std::fs::write(&path, b"changed").unwrap();
    let uncertain = refused();
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(held.code, "file-busy");
    assert_eq!(uncertain.code, "publication");
}

#[test]
fn one_undo_removes_a_129_page_underline_without_losing_the_previous_edit() {
    let mut edits = PilotEdit::new("source.pdf".into(), None);
    let quad = [[20., 60., 100., 60., 20., 50., 100., 50.]];
    edits.highlight(0, page(), &quad).unwrap();
    let pages: Vec<_> = (0..129).map(|i| (i, page(), quad.as_slice())).collect();
    let underlined = |edits: &PilotEdit| {
        edits
            .live()
            .filter(|e| e.fields["subtype"] == "Underline")
            .map(|e| e.page_index)
            .collect::<BTreeSet<_>>()
    };
    edits
        .markup_pages("Underline", &pages, "#ffd400", 1.)
        .unwrap();
    assert_eq!(underlined(&edits), (0..129).collect());
    assert!(edits.undo());
    assert!(underlined(&edits).is_empty());
    assert!(edits.redo());
    assert_eq!(underlined(&edits), (0..129).collect());
    assert!(edits.undo());
    assert_eq!(edits.live().count(), 1);
    assert!(edits.undo());
    assert!(edits.live().next().is_none());
}

#[test]
fn a_highlight_over_pages_is_one_step_and_joins_what_it_meets() {
    let mut edits = PilotEdit::new("source.pdf".into(), None);
    let quad = [[20., 60., 100., 60., 20., 50., 100., 50.]];
    let outside = [[900., 960., 990., 960., 900., 950., 990., 950.]];
    edits.highlight(1, page(), &quad).unwrap();
    let marks = |edits: &PilotEdit| {
        let mut pages: Vec<_> = edits.live().map(|entry| entry.page_index).collect();
        pages.sort_unstable();
        pages
    };
    let wider = [[60., 60., 140., 60., 60., 50., 140., 50.]];
    let pages: [(u32, PageBox, &[[f64; 8]]); 4] = [
        (0, page(), &quad),
        (1, page(), &wider),
        (2, page(), &outside),
        (3, page(), &quad),
    ];
    let first = edits
        .markup_pages("Highlight", &pages, "#ffdf40", 0.5)
        .unwrap();
    assert_eq!(edits.get(&first).unwrap().page_index, 0);
    assert_eq!(marks(&edits), [0, 1, 3]);
    assert!(edits.undo());
    assert_eq!(marks(&edits), [1], "the highlight that was there stays");
    assert!(edits.redo());
    assert_eq!(marks(&edits), [0, 1, 3]);
    assert!(edits.undo());
    assert!(edits.undo());
    assert!(marks(&edits).is_empty());

    let none = edits.markup_pages("Highlight", &pages[2..3], "#ffdf40", 0.5);
    assert_eq!(none.unwrap_err().code, "selection-empty");
}

#[test]
fn markers_accepts_tilted_rtl_rotated_and_cropped_ocr_quads() {
    // Cropped scanned page: MediaBox 595x842, CropBox [9, 36, 568, 824].
    let cropped_page = PageBox {
        view_box: [9., 36., 568., 824.],
        rotation: 0,
        user_unit: 1.,
    };
    let crop_w = 568. - 9.;
    let crop_h = 824. - 36.;

    let tilted_quad =
        |origin_x: f64, origin_y: f64, width: f64, height: f64, deg: f64| -> [f64; 8] {
            let rad = deg.to_radians();
            let (cos, sin) = (rad.cos(), rad.sin());
            let (ax, ay) = (cos * width, sin * width);
            let (cx, cy) = (-sin * height, cos * height);
            [
                origin_x + cx,
                origin_y + cy,
                origin_x + ax + cx,
                origin_y + ay + cy,
                origin_x,
                origin_y,
                origin_x + ax,
                origin_y + ay,
            ]
        };

    // 1. Tilt of 0.3° and 2° on an offset CropBox.
    for deg in [0.3_f64, 2.0_f64, -2.0_f64] {
        let q = tilted_quad(100., 500., 160., 14., deg);
        let (bounds, lines) = geometry::markers(cropped_page, &[q]).unwrap();
        assert_eq!(lines.len(), 1);
        assert!(bounds.valid());
        assert_eq!(bounds, lines[0]);
        let xs = [q[0], q[2], q[4], q[6]];
        let ys = [q[1], q[3], q[5], q[7]];
        let expected_left = (xs.into_iter().reduce(f64::min).unwrap() - 9.) / crop_w;
        let expected_right = (xs.into_iter().reduce(f64::max).unwrap() - 9.) / crop_w;
        let expected_top = (824. - ys.into_iter().reduce(f64::max).unwrap()) / crop_h;
        let expected_bottom = (824. - ys.into_iter().reduce(f64::min).unwrap()) / crop_h;
        assert!((bounds.left - expected_left).abs() < 1e-10);
        assert!((bounds.width - (expected_right - expected_left)).abs() < 1e-10);
        assert!((bounds.top - expected_top).abs() < 1e-10);
        assert!((bounds.height - (expected_bottom - expected_top)).abs() < 1e-10);
    }

    // 2. Mirrored right-to-left (x0 > x1) and reversed corner orders.
    let rtl = [320., 614., 200., 614., 320., 600., 200., 600.];
    let (rtl_bounds, rtl_lines) = geometry::markers(cropped_page, &[rtl]).unwrap();
    assert_eq!(rtl_lines.len(), 1);
    assert!(rtl_bounds.valid());
    assert!((rtl_bounds.left - (200. - 9.) / crop_w).abs() < 1e-10);
    assert!((rtl_bounds.width - 120. / crop_w).abs() < 1e-10);

    // 3. Strongly turned text (90°).
    let vertical = tilted_quad(300., 400., 120., 14., 90.0);
    let (vert_bounds, vert_lines) = geometry::markers(cropped_page, &[vertical]).unwrap();
    assert_eq!(vert_lines.len(), 1);
    assert!(vert_bounds.valid());
    assert!((vert_bounds.width - 14. / crop_w).abs() < 1e-10);
    assert!((vert_bounds.height - 120. / crop_h).abs() < 1e-10);

    // 4. Glyph sticking past the crop edge clips to the crop box; fully-outside and empty quads drop.
    let past_left_and_top = [2., 832., 80., 832., 2., 810., 80., 810.];
    let fully_outside = [580., 500., 595., 500., 580., 480., 595., 480.];
    let empty_quad = [200., 500., 200., 500., 200., 500., 200., 500.];
    let (clipped_bounds, clipped_lines) = geometry::markers(
        cropped_page,
        &[fully_outside, empty_quad, past_left_and_top],
    )
    .unwrap();
    assert_eq!(clipped_lines.len(), 1);
    assert!(clipped_bounds.valid());
    assert_eq!(clipped_bounds.left, 0.0);
    assert_eq!(clipped_bounds.top, 0.0);
    assert!((clipped_bounds.width - (80. - 9.) / crop_w).abs() < 1e-10);
    assert!((clipped_bounds.height - (824. - 810.) / crop_h).abs() < 1e-10);

    // 5. Fails with "selection-empty" only when no usable boxes remain.
    let mut session = PilotEdit::new("unused.pdf".into(), None);
    let err_empty = session.highlight(0, cropped_page, &[]).unwrap_err();
    assert_eq!(err_empty.code, "selection-empty");
    let err_outside = session
        .highlight(0, cropped_page, &[fully_outside, empty_quad])
        .unwrap_err();
    assert_eq!(err_outside.code, "selection-empty");
    assert!(!session.undo());

    // 6. All four markup subtypes succeed on tilted + RTL + cropped OCR quads;
    //    Highlight unions overlapping tilted lines while Underline keeps per-quad rects.
    let line_1 = tilted_quad(60., 520., 400., 14., 2.0);
    let line_2 = tilted_quad(60., 504., 400., 14., 2.0);
    for subtype in ["Highlight", "Underline", "StrikeOut", "Squiggly"] {
        let mut edits = PilotEdit::new("unused.pdf".into(), None);
        let id = edits
            .markup(
                subtype,
                0,
                cropped_page,
                &[line_1, line_2, rtl],
                "#ffd400",
                0.5,
            )
            .unwrap();
        let entity = edits.get(&id).unwrap();
        let rects: Vec<geometry::Rect> =
            serde_json::from_value(entity.fields["quadPoints"].clone()).unwrap();
        assert!(!rects.is_empty());
        assert!(rects.iter().all(geometry::Rect::valid));
        if subtype == "Highlight" {
            for (i, a) in rects.iter().enumerate() {
                for b in &rects[i + 1..] {
                    assert!(
                        !geometry::overlaps(a, b),
                        "Highlight union must not double-paint overlapping tilted lines"
                    );
                }
            }
        } else {
            assert_eq!(
                rects.len(),
                3,
                "{subtype} must keep one marker rect per usable quad"
            );
        }
    }

    // 7. Rect::from_pdf keeps strict bounds validation for notes and labels.
    assert!(geometry::Rect::from_pdf(cropped_page, [2., 810., 80., 832.]).is_err());
    assert!(geometry::Rect::from_pdf(cropped_page, [80., 500., 40., 520.]).is_err());
    assert!(geometry::Rect::from_pdf(cropped_page, [50., 500., 150., 520.]).is_ok());
}

#[test]
fn preview_refusal_keeps_the_note_mutation_and_undo_history() {
    let mut edits = PilotEdit::new("source.pdf".into(), None);
    let note = entity(
        Kind::TextBox,
        0,
        None,
        json!({ "text": "ܫܠܳܡܳܐ", "rect": {"left": 0.1, "top": 0.2, "width": 0.4, "height": 0.3},
            "fontSize": 12., "rotation": 0, "color": "#111827" }),
    );
    let id = note.identity.id.clone();
    edits.appearances.insert(
        id.clone(),
        Arc::new(Appearance {
            digest: "current".into(),
            document: "pdf".into(),
        }),
    );
    edits.push(note).unwrap();
    let print = Shaped::Ready(crate::history::semantic::Snapshot::from_entity(
        edits.get(&id).unwrap(),
    ));
    edits.shaped.insert(id.clone(), print);
    let request = kinds::text_box(edits.history.annotations().get(&id).unwrap(), page()).unwrap();
    assert!(!edits.discard_preview("superseded"));
    assert_eq!(edits.displays(None, &|_| true).count(), 1);
    assert_eq!(edits.overlays().count(), 0, "the engine paints the preview");
    assert!(edits.discard_preview("current"));
    assert!(edits.appearances().is_empty());
    assert_eq!(edits.displays(None, &|_| true).count(), 0);
    assert_eq!(edits.overlays().count(), 1, "the view outlines it instead");
    assert!(edits.dirty());
    assert!(edits.undo());
    assert!(!edits.dirty());
    assert!(edits.redo());
    assert!(
        !edits.stale_previews(),
        "the refused preview is not shaped again"
    );
    assert_eq!(edits.note_edits(&[page()]).added[0].text, "ܫܠܳܡܳܐ");
    assert_eq!(
        kinds::text_box(edits.history.annotations().get(&id).unwrap(), page()).unwrap(),
        request
    );
}

/// A Quit gives a hung export little time, so its stop must reach the copy with the edits too.
#[test]
fn a_stopped_output_does_not_write_the_edits_into_its_copy() {
    let mut edits = PilotEdit::new("source.pdf".into(), None);
    let quad = [[30., 100., 110., 100., 30., 90., 110., 90.]];
    edits.highlight(0, page(), &quad).unwrap();
    let output = edits.output_edits([page()].into());
    let stop = crate::jobs::Stop::default();
    stop.stop();
    let error = output.apply(Path::new("source.pdf"), &stop).err().unwrap();
    assert_eq!(error.code, "cancelled");
    assert!(edits.dirty());
}

#[test]
fn every_kind_lives_many_times_and_undoes_one_command_at_a_time() {
    let mut edits = PilotEdit::new("source.pdf".into(), None);
    let quad = [[30., 100., 110., 100., 30., 90., 110., 90.]];
    edits.highlight(0, page(), &quad).unwrap();
    edits
        .highlight(0, page(), &[[30., 60., 110., 60., 30., 50., 110., 50.]])
        .unwrap();
    let underline = edits
        .markup("Underline", 0, page(), &quad, "#00aa00", 1.)
        .unwrap();
    assert!(
        edits
            .markup("Bold", 0, page(), &quad, "#00aa00", 1.)
            .is_err()
    );
    let shape = edits
        .create(
            Kind::Shape,
            0,
            json!({"tool": "rectangle", "rect": {"left": 0.1, "top": 0.1, "width": 0.2, "height": 0.2},
                "strokeColor": "#ff0000", "strokeWidth": 2, "fill": null, "opacity": 1}),
        )
        .unwrap();
    assert!(shape.starts_with(kinds::SHAPE_PREFIX));
    assert_eq!(edits.overlays().count(), 4);
    assert!(edits.move_by(&shape, 0.05, 0.05).unwrap());
    assert!(
        !edits.move_by(&underline, 0.05, 0.).unwrap(),
        "markup stays with its text"
    );
    edits.remove(&underline).unwrap();
    assert!(edits.get(&underline).is_none());
    assert_eq!(edits.overlays().count(), 3);
    assert!(edits.undo());
    assert!(edits.get(&underline).is_some());
    assert!(edits.undo());
    let moved = edits.get(&shape).unwrap();
    assert_eq!(moved.fields["rect"]["left"], 0.1);
    // Re-applying the same highlight leaves the edit history untouched.
    let before = edits.generation();
    edits.highlight(0, page(), &quad).unwrap();
    assert_eq!(edits.generation(), before);
    assert!(edits.redo());
    assert!(edits.undo());
    // A new edit discards the redo tail.
    edits
        .highlight(0, page(), &[[30., 80., 110., 80., 30., 70., 110., 70.]])
        .unwrap();
    assert!(!edits.redo());
}

#[test]
fn an_overlapping_highlight_of_the_same_colour_merges_as_one_command() {
    let mut edits = PilotEdit::new("source.pdf".into(), None);
    let first = [[30., 100., 110., 100., 30., 90., 110., 90.]];
    let wider = [[30., 100., 160., 100., 30., 90., 160., 90.]];
    let id = edits
        .markup("Highlight", 0, page(), &first, "#ffdd00", 0.35)
        .unwrap();
    let merged = edits
        .markup("Highlight", 0, page(), &wider, "#FD0", 0.35)
        .unwrap();
    assert_eq!(merged, id, "the existing highlight takes the union");
    let live: Vec<_> = edits.live().collect();
    assert_eq!(live.len(), 1);
    let lines: Vec<geometry::Rect> =
        serde_json::from_value(live[0].fields["quadPoints"].clone()).unwrap();
    assert_eq!(lines.len(), 1, "one rectangle, painted once");
    let merged_width = lines[0].width;
    // One Undo returns to the first highlight alone.
    assert!(edits.undo());
    assert_eq!(edits.live().count(), 1);
    let lines: Vec<geometry::Rect> =
        serde_json::from_value(edits.get(&id).unwrap().fields["quadPoints"].clone()).unwrap();
    assert!(lines[0].width < merged_width - 1e-6);
    // Another colour, or another markup, stays its own annotation.
    edits
        .markup("Highlight", 0, page(), &wider, "#22c55e", 0.35)
        .unwrap();
    edits
        .markup("Underline", 0, page(), &wider, "#ffd400", 1.)
        .unwrap();
    assert_eq!(edits.live().count(), 3);
}

#[test]
fn a_highlight_over_commented_ones_keeps_every_comment() {
    let mut edits = PilotEdit::new("source.pdf".into(), None);
    let line = |from: f64, to: f64| [[from, 100., to, 100., from, 90., to, 90.]];
    let mut commented = |from, to, text: &str| {
        let id = edits
            .markup("Highlight", 0, page(), &line(from, to), "#ffd400", 0.35)
            .unwrap();
        let patch = json!({ "contents": text }).as_object().unwrap().clone();
        edits.update(&id, patch).unwrap();
        id
    };
    let ids = [
        commented(30., 60., "First"),
        commented(80., 110., "Second"),
        commented(130., 160., "First"),
    ];
    edits
        .markup("Highlight", 0, page(), &line(50., 140.), "#ffd400", 0.35)
        .unwrap();
    let live: Vec<_> = edits.live().collect();
    assert_eq!(live.len(), 1);
    let contents = live[0].fields["contents"].as_str().unwrap();
    let mut comments: Vec<_> = contents.split("\n\n").collect();
    // Highlights of the same millisecond have no fixed order.
    comments.sort_unstable();
    assert_eq!(comments, ["First", "Second"]);
    // One Undo returns each highlight with its own comment.
    assert!(edits.undo());
    let back = ids.map(|id| edits.get(&id).unwrap().fields["contents"].clone());
    assert_eq!(back, ["First", "Second", "First"]);
}

#[test]
fn a_press_finds_the_topmost_annotation_of_its_page() {
    let mut edits = PilotEdit::new("source.pdf".into(), None);
    let below = edits
        .create(
            Kind::Note,
            0,
            json!({"contents": "", "position": {"left": 0.1, "top": 0.1, "width": 0.3, "height": 0.3},
                "color": "#ffcc00", "open": false}),
        )
        .unwrap();
    let above = edits
        .create(
            Kind::Note,
            0,
            json!({"contents": "", "position": {"left": 0.2, "top": 0.2, "width": 0.3, "height": 0.3},
                "color": "#ffcc00", "open": false}),
        )
        .unwrap();
    let at = |index, point| {
        edits
            .entity_at(index, page(), point, 0.005)
            .map(|e| e.identity.id.clone())
    };
    assert_eq!(at(0, [0.25, 0.25]), Some(above.clone()));
    assert_eq!(at(0, [0.15, 0.15]), Some(below.clone()));
    assert_eq!(at(1, [0.25, 0.25]), None);
    assert_eq!(at(0, [0.9, 0.9]), None);
    assert_eq!(at(0, [0.097, 0.2]), Some(below.clone()), "within the slop");
    assert_eq!(at(0, [0.09, 0.2]), None);
}

#[test]
fn a_note_date_without_a_time_zone_keeps_its_written_time() {
    let mut imported: Value = serde_json::from_str(include_str!("kinds.parse.json")).unwrap();
    let note = imported
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|entry| entry["kind"] == "note")
        .unwrap();
    // Both say 14:00 on 15 June 2026. Only the second says UTC.
    let created = 1_781_532_000_000_i64;
    let modified = created;
    note["createdAt"] = created.into();
    note["modifiedAt"] = modified.into();
    note["zonelessDates"] = json!(["createdAt"]);
    let entity = kinds::from_parse(note).unwrap();
    let read = entity.fields["createdAt"].as_i64().unwrap();
    let shown = crate::local_time::local_datetime(read).unwrap();
    assert_eq!(shown.to_string(), "2026-06-15T14:00:00");
    assert_eq!(entity.fields["modifiedAt"], modified);
    assert!(!entity.fields.contains_key("zonelessDates"));
}

#[test]
fn moving_imported_text_keeps_its_paint_until_an_edit_or_resize() {
    for inline in [true, false] {
        let scratch = Scratch::create().unwrap();
        let source = scratch.path().join("labels.pdf");
        std::fs::write(&source, b"%PDF-1.7\nsource").unwrap();
        let mut imported: Value = serde_json::from_str(include_str!("kinds.parse.json")).unwrap();
        if inline {
            imported[1]["recoveryData"] = json!("original-appearance");
        }
        let label = kinds::from_parse(&imported[1]).unwrap();
        let id = label.identity.id.clone();
        let mut edits = PilotEdit::new(source, None);
        edits.import(vec![label], "1").unwrap();
        let request = |edits: &PilotEdit, restore: bool| {
            let label = edits.get(&id).unwrap();
            let mut request = kinds::text_box(label, page()).unwrap();
            let scratch = Scratch::create().unwrap();
            // No space for a second PDF. The reserved name cannot be created.
            if !restore {
                std::fs::create_dir(scratch.path().join("original-labels.pdf")).unwrap();
            }
            let input = edits
                .document
                .restore_labels(
                    &edits.history,
                    std::iter::once((&mut request, label)),
                    |_| Some(page()),
                    &scratch,
                )
                .unwrap();
            assert_eq!(input.is_some(), restore && !inline);
            request
        };
        let before = request(&edits, false);
        assert!(before.get("originalAppearance").is_none());
        assert!(edits.move_by(&id, 0.1, -0.2).unwrap());
        let moved = request(&edits, false);
        assert_ne!(moved["rect"], before["rect"]);
        assert!(moved.get("originalAppearance").is_none());
        for change in [
            json!({"text":"Replacement"}),
            json!({"fontSize":16}),
            json!({"color":"#cc0011"}),
            json!({"rect":{"left":0.2,"top":0.5,"width":0.6,"height":0.2}}),
        ] {
            edits
                .update(&id, change.as_object().unwrap().clone())
                .unwrap();
            assert!(request(&edits, false).get("originalAppearance").is_none());
            assert!(edits.undo());
            let restored = request(&edits, false);
            assert_eq!(restored["rect"], moved["rect"]);
            assert_eq!(restored["originalAppearance"], moved["originalAppearance"]);
        }
        edits
            .update(&id, json!({"text":"Saved"}).as_object().unwrap().clone())
            .unwrap();
        let history = Arc::make_mut(&mut edits.history);
        let save = history.begin_save(Some("1".into()));
        history.settle(save, Settled::Published(&[])).unwrap();
        assert!(edits.undo());
        let undone = request(&edits, false);
        assert_eq!(undone["rect"], moved["rect"]);
        if inline {
            assert_eq!(
                undone["originalAppearance"]["recoveryData"],
                "original-appearance"
            );
        } else {
            assert!(undone.get("originalAppearance").is_none());
        }
        assert!(edits.undo());
        let opened = request(&edits, true);
        assert_eq!(opened["rect"], before["rect"]);
        assert!(opened["originalAppearance"].is_object());
    }
}

#[test]
fn turning_a_moved_imported_label_names_the_page_frame_and_undo_restores_its_paint() {
    let page = PageBox {
        rotation: 90,
        ..page()
    };
    let mut imported: Value = serde_json::from_str(include_str!("kinds.parse.json")).unwrap();
    let label = &mut imported[1];
    label["rect"] = json!({"left":0.25,"top":0.35,"width":0.4,"height":0.15});
    label["rotation"] = json!(90);
    label["recoveryData"] = json!("original");
    let label = kinds::from_parse(label).unwrap();
    let id = label.identity.id.clone();
    let mut edits = PilotEdit::new("source.pdf".into(), None);
    edits.import(vec![label], "1").unwrap();
    let request = |edits: &PilotEdit| kinds::text_box(edits.get(&id).unwrap(), page).unwrap();
    let original = request(&edits);
    assert!(edits.move_by(&id, 0.05, 0.1).unwrap());
    let moved = request(&edits);
    assert_ne!(moved["rect"], original["rect"]);
    assert_eq!(moved["originalAppearance"]["recoveryData"], "original");
    for (degrees, angle) in [(-90., 0), (90., 180)] {
        assert!(
            edits
                .change_selection([(id.as_str(), AnnotationEdit::Turn(&[page], degrees))])
                .unwrap()
        );
        let turned = request(&edits);
        assert_eq!(turned["pageRotation"], 90);
        assert_eq!(turned["rotation"], angle);
        assert_eq!(turned["rect"], moved["rect"]);
        assert!(turned.get("originalAppearance").is_none());
        assert!(edits.undo());
        let restored = request(&edits);
        assert_eq!(restored["rotation"], 90);
        assert_eq!(restored["rect"], moved["rect"]);
        assert_eq!(restored["originalAppearance"], moved["originalAppearance"]);
    }
}

#[test]
fn undo_restores_imported_freetext_paint_and_redo_uses_the_edit() {
    let mut imported: Value = serde_json::from_str(include_str!("kinds.parse.json")).unwrap();
    let label = &mut imported[1];
    label["recoveryData"] = json!("original-appearance");
    let original = kinds::from_parse(label).unwrap();
    let id = original.identity.id.clone();
    let mut edits = PilotEdit::new("source.pdf".into(), None);
    edits.import(vec![original], "1").unwrap();
    let request = |edits: &PilotEdit| kinds::text_box(edits.get(&id).unwrap(), page()).unwrap();
    edits
        .update(
            &id,
            serde_json::from_value(json!({"text":"new label"})).unwrap(),
        )
        .unwrap();
    assert_eq!(request(&edits)["text"], "new label");
    assert!(request(&edits).get("originalAppearance").is_none());
    assert!(edits.undo());
    assert_eq!(request(&edits)["text"], "box");
    assert_eq!(
        request(&edits)["originalAppearance"]["recoveryData"],
        "original-appearance"
    );
    assert!(edits.redo());
    assert!(request(&edits).get("originalAppearance").is_none());
}

#[test]
fn page_slices_come_from_one_walk_over_the_annotations() {
    let note = serde_json::from_str::<Vec<Value>>(include_str!("kinds.parse.json"))
        .unwrap()
        .iter()
        .filter_map(kinds::from_parse)
        .find(|entity| entity.kind == Kind::Note)
        .unwrap();
    let notes: Vec<Entity> = (0..8)
        .map(|index| Entity {
            identity: EntityIdentity {
                id: format!("anno_{index}"),
                pdf_ref: Some(format!("{} 0 R", 100 + index)),
            },
            page_index: index / 2,
            ..note.clone()
        })
        .collect();
    let ids: Vec<String> = notes.iter().map(|e| e.identity.id.clone()).collect();
    let mut edits = PilotEdit::new("source.pdf".into(), None);
    edits.import(notes, "1").unwrap();
    edits.remove("anno_7").unwrap();
    LIVE_WALKS.set(0);
    let slices: Vec<(u32, Value)> = edits.displays(Some(&ids), &|_| true).collect();
    assert_eq!(LIVE_WALKS.get(), 1, "one walk, however many pages changed");
    let entries = |first: &str, second: &str| json!([{"action":"delete","id":first}, {"action":"delete","id":second}]);
    assert_eq!(
        slices
            .into_iter()
            .map(|(page, slice)| (page, slice["edits"]["entries"].clone()))
            .collect::<Vec<_>>(),
        [
            (1, entries("100R", "101R")),
            (2, entries("102R", "103R")),
            (3, entries("104R", "105R")),
            (4, entries("107R", "106R")),
        ]
    );
}

#[test]
fn saved_changes_hide_their_object_and_new_ones_paint_over_it() {
    let mut edits = PilotEdit::new("source.pdf".into(), None);
    let entities: Vec<Entity> =
        serde_json::from_str::<Vec<Value>>(include_str!("kinds.parse.json"))
            .unwrap()
            .iter()
            .filter_map(kinds::from_parse)
            .collect();
    edits.import(entities, "1").unwrap();
    assert!(edits.ready());
    assert!(!edits.dirty());
    assert_eq!(edits.displays(None, &|_| true).count(), 0);
    let icons = |edits: &PilotEdit| {
        edits
            .note_icons_on(0)
            .map(|e| e.identity.id.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(icons(&edits), ["anno_n1"]);
    assert!(edits.move_by("anno_n1", -0.1, 0.).unwrap());
    assert!(
        icons(&edits).is_empty(),
        "a changed note paints as an overlay"
    );
    assert!(edits.undo());
    assert!(edits.move_by("evb-shape:anno_s1", 0.1, 0.).unwrap());
    edits.remove("evb-shape:anno_ink").unwrap();
    let (page_number, slice) = edits.displays(None, &|_| true).next().unwrap();
    assert_eq!(page_number, 1);
    assert_eq!(
        slice["edits"]["entries"],
        json!([{"action":"delete","id":"17R"}, {"action":"delete","id":"15R"}])
    );
    assert_eq!(
        edits
            .overlays()
            .map(|e| e.identity.id.as_str())
            .collect::<Vec<_>>(),
        ["evb-shape:anno_s1"]
    );
    let removed = edits.note_edits(&[page()]).removed;
    assert!(removed.contains(&(1, "15R".to_owned())));
}

#[test]
fn saved_references_become_display_deletes_after_undo() {
    assert_eq!(compact_reference("12 0 R").as_deref(), Some("12R"));
    assert_eq!(compact_reference("12 3 R").as_deref(), Some("12R3"));
    assert_eq!(compact_reference("12R"), None);
}

const ORIGINAL: &[u8] = b"%PDF-1.7\n% source\n%%EOF\n";
const DELTA: &[u8] = b"\n% materialized edit\n%%EOF\n";

fn recovered_working_copy() -> (PathBuf, PilotEdit) {
    use crate::store::directory::MutationResult;
    use std::fs;
    let root = store::testing::scratch("recovered-publication");
    let source = root.join("source.pdf");
    fs::write(&source, ORIGINAL).unwrap();
    let store = Store::open(&root.join("profile-copy/document-store")).unwrap();
    let mut directory = DocumentDirectory::create(
        &store,
        Name::File("source.pdf"),
        Some("work".into()),
        Init::Destination(&source),
    )
    .unwrap();
    assert!(matches!(
        directory
            .mutate(None, Mutation::new(Change::Append(DELTA)))
            .unwrap(),
        MutationResult::Committed(_)
    ));
    drop(directory);
    let directory = DocumentDirectory::open(&store, "work").unwrap();
    let (recovered, drafts) =
        PilotEdit::recover(source.clone(), &store, directory, "tab", |_| None).unwrap();
    assert!(recovered.dirty());
    assert!(drafts.is_empty());
    assert!(!recovered.history.dirty());
    assert_eq!(fs::read(&source).unwrap(), ORIGINAL);
    (root, recovered)
}

#[test]
fn a_missing_working_copy_names_the_loss_and_keeps_the_destination_untouched() {
    let (root, mut recovered) = recovered_working_copy();
    let path = recovered.working().unwrap().path.clone();
    std::fs::remove_file(&path).unwrap();
    let failure = recovered.save(None, "", &[]).unwrap_err();
    assert_eq!(failure.code, "working-copy-missing");
    assert!(recovered.dirty());
    assert_eq!(std::fs::read(root.join("source.pdf")).unwrap(), ORIGINAL);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn recovered_working_bytes_are_publishable_without_replaying_annotations() {
    let (root, mut recovered) = recovered_working_copy();
    let source = root.join("source.pdf");
    assert_eq!(recovered.save(None, "", &[]).unwrap(), Saved::Done);
    assert_eq!(std::fs::read(&source).unwrap(), [ORIGINAL, DELTA].concat());
    assert!(!recovered.dirty());
    assert_eq!(recovered.save(None, "", &[]).unwrap_err().code, "unchanged");
    recovered.retire(false).unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

/// A page move wrote a change into the working bytes; set back to the saved value, it is only in the drafts.
#[test]
fn metadata_set_back_after_a_page_move_comes_back_after_a_crash() {
    use crate::history::{
        metadata::{Metadata, Opening, normalize},
        pages::PageMap,
    };
    let bookmarks = |title: &str| {
        Some(vec![
            json!({"title": title, "pageIndex": 2, "namedDest": null, "bold": false,
            "italic": false, "color": null, "items": []}),
        ])
    };
    let saved = Metadata {
        labels: Some(normalize(&[], 3)),
        bookmarks: bookmarks("Chapter"),
        opening: Some(Opening(Some(2))),
    };
    let mut labels = saved.clone();
    labels.labels.as_mut().unwrap()[0].prefix = "A-".into();
    for changed in [
        labels,
        Metadata {
            bookmarks: bookmarks("Renamed"),
            ..saved.clone()
        },
        Metadata {
            opening: Some(Opening(None)),
            ..saved.clone()
        },
    ] {
        let (root, mut edits) = recovered_working_copy();
        // The saved file as it was read before the move.
        edits.unpublished = false;
        edits.import(Vec::new(), "read").unwrap();
        edits.import_metadata(saved.clone());
        let history = Arc::make_mut(&mut edits.history);
        let moved = history.revision();
        history.set_revision(moved - 1);
        let map = PageMap::move_pages(3, &[1], 0).unwrap();
        history
            .record_pages(moved, map, Vec::new(), changed.clone(), None, &[])
            .unwrap();
        edits.unpublished = true;
        assert!(edits.set_metadata(saved.clone()).unwrap());
        assert!(!edits.history.dirty() && edits.history.pending());

        let permit = Arc::new(());
        edits
            .clone()
            .store_drafts("read", &NoteDrafts::new(), &Arc::downgrade(&permit))
            .unwrap();
        let store = edits.document.store.clone().unwrap();
        drop(edits);
        let directory = DocumentDirectory::open(&store, "work").unwrap();
        let (mut back, _) =
            PilotEdit::recover(root.join("source.pdf"), &store, directory, "tab", |_| None)
                .unwrap();
        back.import(Vec::new(), "read").unwrap();
        back.import_metadata(changed);
        assert_eq!(*back.metadata(), saved);
        drop(back);
        std::fs::remove_dir_all(root).unwrap();
    }
}

/// Saves into the failure `prepare` injects, then discards. Answers the files with their bytes after each
/// of the two steps.
fn save_fails_then_discard(prepare: impl FnOnce(&Path)) -> [Vec<(String, Vec<u8>)>; 2] {
    let (root, mut edits) = recovered_working_copy();
    let files = || {
        let mut names = store::fsio::list(&root).unwrap();
        names.retain(|name| name != "profile-copy");
        names.sort();
        names
            .into_iter()
            .map(|name| (name.clone(), std::fs::read(root.join(name)).unwrap()))
            .collect()
    };
    prepare(&root);
    let error = edits.save(None, "", &[]).unwrap_err();
    store::drill::testing::clear();
    assert_eq!(error.code, "publication");
    let saved = files();
    edits.retire(true).unwrap();
    let discarded = files();
    std::fs::remove_dir_all(root).unwrap();
    [saved, discarded]
}

fn named(files: &[(&str, &[u8])]) -> Vec<(String, Vec<u8>)> {
    files
        .iter()
        .map(|(name, bytes)| ((*name).to_owned(), bytes.to_vec()))
        .collect()
}

/// Discard removes the only record of where a failed Save moved the original, so the original must be visible
/// by then: under its own name, or beside a new file that had already taken that name.
#[test]
fn discard_after_a_failed_save_never_loses_the_original() {
    use crate::store::drill::{Forced, testing};
    let edited = [ORIGINAL, DELTA].concat();
    for (points, installed) in [
        (&["s4-exchange", "s4-displaced"][..], false),
        (
            &[
                "s4-exchange",
                "move-write-through",
                "move-hard-link",
                "move-exclusive-rename",
                "move-plain-rename",
            ],
            false,
        ),
        (&["s4-exchanged"], false),
        (&["s4-exchange", "move-write-through", "move-linked"], true),
        (&["s4-replaced"], true),
    ] {
        if cfg!(windows) && points == ["s4-exchanged"] {
            continue;
        }
        for taken in [false, true] {
            let [_, discarded] = save_fails_then_discard(|root| {
                if taken {
                    std::fs::write(root.join("source (original).pdf"), b"older copy").unwrap();
                }
                for point in points {
                    testing::on(point, || Err(std::io::Error::other(Forced)));
                }
            });
            let expected = match (installed, taken) {
                (false, false) => named(&[("source.pdf", ORIGINAL)]),
                (false, true) => named(&[
                    ("source (original).pdf", b"older copy"),
                    ("source.pdf", ORIGINAL),
                ]),
                (true, false) => {
                    named(&[("source (original).pdf", ORIGINAL), ("source.pdf", &edited)])
                }
                (true, true) => named(&[
                    ("source (original 2).pdf", ORIGINAL),
                    ("source (original).pdf", b"older copy"),
                    ("source.pdf", &edited),
                ]),
            };
            assert_eq!(discarded, expected, "{points:?}, taken: {taken}");
        }
    }
}

/// Another program creates the name while the original is aside: neither the failed Save nor the Discard
/// replaces that file, and the original stays beside it.
#[test]
fn a_file_created_during_a_failed_save_is_never_replaced() {
    use crate::store::drill::{Forced, testing};
    const FOREIGN: &[u8] = b"another program's file";
    let refuse = |point: &str| testing::on(point, || Err(std::io::Error::other(Forced)));
    // Before the new file takes the name; before the original takes it back; after the exchange.
    for case in ["promotion", "restore", "exchange"] {
        if cfg!(windows) && case == "exchange" {
            continue;
        }
        let [saved, discarded] = save_fails_then_discard(|root| {
            let (source, staged) = (root.join("source.pdf"), root.join("foreign"));
            let create = move || {
                std::fs::write(&staged, FOREIGN)?;
                std::fs::rename(&staged, &source)
            };
            match case {
                "promotion" => {
                    refuse("s4-exchange");
                    testing::on("s4-displaced", create);
                }
                "restore" => {
                    refuse("s4-exchange");
                    refuse("s4-displaced");
                    testing::on(
                        if cfg!(windows) {
                            "move-write-through"
                        } else {
                            "move-hard-link"
                        },
                        create,
                    );
                }
                _ => testing::on("s4-exchanged", move || {
                    create()?;
                    Err(std::io::Error::other(Forced))
                }),
            }
        });
        let at_source = |files: &[(String, Vec<u8>)]| {
            files
                .iter()
                .find(|(name, _)| name == "source.pdf")
                .map(|(_, bytes)| bytes.clone())
        };
        assert_eq!(at_source(&saved).as_deref(), Some(FOREIGN), "{case}");
        assert!(saved.iter().any(|(_, bytes)| bytes == ORIGINAL), "{case}");
        assert_eq!(
            discarded,
            named(&[("source (original).pdf", ORIGINAL), ("source.pdf", FOREIGN)]),
            "{case}"
        );
    }
}

#[test]
fn a_cancelled_draft_worker_does_not_reopen_a_retired_document() {
    let edits = PilotEdit::new("unreachable.pdf".into(), None);
    let permit = Arc::new(());
    let pending = Arc::downgrade(&permit);
    drop(permit);
    edits.retire(true).unwrap();
    let notes = NoteDrafts::from([(
        "tab".to_owned(),
        NoteDraft::new(0, page(), [30., 90., 110., 100.], 14.).unwrap(),
    )]);
    edits.clone().store_drafts("", &notes, &pending).unwrap();
    assert!(edits.directory_id().is_none());
}

#[test]
fn annotation_import_keeps_a_new_stroke_over_an_identical_saved_stroke() {
    let mut edits = PilotEdit::new("source.pdf".into(), None);
    let id = edits
        .ink(0, &[vec![[0.1, 0.2], [0.2, 0.3]]], "#123456", 2., 1.)
        .unwrap();
    let mut saved = edits.get(&id).unwrap().clone();
    saved.identity.id = "saved".into();
    saved.identity.pdf_ref = Some("22 0 R".into());
    saved.persisted_revision = 0;
    edits.import(vec![saved], "rev-1").unwrap();
    assert_eq!(edits.live().count(), 2);
    assert!(edits.undo());
    assert_eq!(edits.live().next().unwrap().identity.id, "saved");
    assert!(!edits.dirty());
}

#[test]
fn fresh_markup_keeps_the_same_checkpoint_across_the_first_read() {
    let root = store::testing::scratch("drafts-wait");
    let source = root.join("source.pdf");
    std::fs::write(&source, b"%PDF-1.7\n% source\n%%EOF\n").unwrap();
    let store = Store::open(&root.join("profile-copy/document-store")).unwrap();
    let mut edits = PilotEdit::new(source.clone(), Some(store));
    edits
        .highlight(0, page(), &[[30., 100., 110., 100., 30., 90., 110., 90.]])
        .unwrap();
    let revision = engine::file_revision(&source).unwrap();
    let permit = Arc::new(());
    let notes = NoteDrafts::new();
    edits
        .clone()
        .store_drafts(&revision, &notes, &Arc::downgrade(&permit))
        .unwrap();
    let directory = edits
        .directory_id()
        .expect("a new edit is recoverable immediately");
    edits.import(Vec::new(), "1").unwrap();
    edits
        .clone()
        .store_drafts(&revision, &notes, &Arc::downgrade(&permit))
        .unwrap();
    assert_eq!(edits.directory_id(), Some(directory));
    edits.retire(true).unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_comment_edits_and_discards_contents_without_removing_its_host() {
    for subtype in ["Highlight", "Underline", "StrikeOut", "Squiggly"] {
        let mut edits = PilotEdit::new("source.pdf".into(), None);
        let id = edits
            .markup(
                subtype,
                0,
                page(),
                &[[30., 100., 110., 100., 30., 90., 110., 90.]],
                "#ffdf40",
                0.5,
            )
            .unwrap();
        let host = edits.get(&id).unwrap();
        let lines = host.fields["quadPoints"].clone();
        let mut draft = NoteDraft::editing(host).expect("markup can host a comment");
        assert_eq!(draft.text, "");
        for text in ["first", "שלום", ""] {
            draft.text = text.into();
            edits.accept_sticky(draft).unwrap();
            let current = edits.get(&id).unwrap();
            assert_eq!(current.fields["quadPoints"], lines);
            assert_eq!(current.fields["subtype"], subtype);
            draft = NoteDraft::editing(current).unwrap();
            assert_eq!(draft.text, text);
            assert_eq!(edits.live().count(), 1);
        }
        assert!(edits.undo());
        assert_eq!(edits.get(&id).unwrap().fields["contents"], "שלום");
    }
}

#[test]
fn a_new_sticky_note_stands_around_the_clicked_place_and_stays_on_the_page() {
    let page = page();
    let [left, bottom, right, top] = page.view_box;
    let half = 10. / page.user_unit;
    let middle = |at| {
        let rect = NoteDraft::sticky(0, page, at, "#f59e0b")
            .unwrap()
            .marker()
            .unwrap();
        let place = |x: f64, y: f64| {
            geometry::Rect::from_pdf(page, [x - half, y - half, x + half, y + half]).unwrap()
        };
        (rect, place)
    };
    let (rect, place) = middle([100., 100.]);
    assert_eq!(rect, place(100., 100.));
    let (rect, place) = middle([left, top]);
    assert_eq!(rect, place(left + half, top - half));
    let (rect, place) = middle([right, bottom]);
    assert_eq!(rect, place(right - half, bottom + half));
}

#[test]
fn a_recovered_draft_does_not_patch_a_namesake_on_another_sheet() {
    for mut draft in [
        NoteDraft::sticky(0, page(), [60., 70.], "#ffd400").unwrap(),
        NoteDraft::new(0, page(), [30., 50., 90., 80.], 12.).unwrap(),
    ] {
        let mut edits = PilotEdit::new("source.pdf".into(), None);
        let mut other = draft.annotation().clone();
        other.page_index = 1;
        let key = if draft.sticky_note() {
            "contents"
        } else {
            "text"
        };
        other.fields[key] = json!("Beta");
        let id = draft.id().to_owned();
        edits.push(other).unwrap();
        draft.recovered = true;
        draft.existing = true;
        draft.text = "Alpha!".into();
        edits.reconcile_recovered_note(&mut draft, page());
        assert_ne!(draft.id(), id);
        assert_eq!(draft.text, "Alpha!");
        assert!(draft.has_local_changes());
        if draft.sticky_note() {
            edits.accept_sticky(draft).unwrap();
            assert_eq!(edits.live().count(), 2);
        }
        assert_eq!(edits.get(&id).unwrap().fields[key], "Beta");
    }
}

#[test]
fn recovered_text_survives_a_replacement_reusing_the_label_name_and_object_number() {
    let mut edits = PilotEdit::new("source.pdf".into(), None);
    Arc::get_mut(&mut edits.document).unwrap().recovery_file = RecoveryFile::Changed;
    let mut original = NoteDraft::new(0, page(), [30., 50., 90., 80.], 12.)
        .unwrap()
        .annotation()
        .clone();
    original.identity.pdf_ref = Some("12 0 R".into());
    original.fields["text"] = json!("Alpha");
    let id = original.identity.id.clone();
    let mut draft = NoteDraft::editing(&original).unwrap();
    draft.text = "Alpha!".into();
    draft.recovered = true;
    original.fields["text"] = json!("Beta");
    edits.import(vec![original], "replacement").unwrap();
    edits.reconcile_recovered_note(&mut draft, page());
    let mut label = draft.annotation().clone();
    label.fields["text"] = json!(draft.text);
    let request = kinds::text_box(&label, page()).unwrap();
    assert!(request.get("annotationId").is_none());
    assert_ne!(request["stableKey"], id);
    assert_eq!(request["text"], "Alpha!");
    assert_eq!(edits.get(&id).unwrap().fields["text"], "Beta");
}

#[test]
fn sticky_notes_and_ink_strokes_are_annotations_of_their_own() {
    let mut edits = PilotEdit::new("source.pdf".into(), None);
    let mut sticky = NoteDraft::sticky(0, page(), [200., 118.], "#f59e0b").unwrap();
    assert!(sticky.sticky_note());
    let position: geometry::Rect =
        serde_json::from_value(sticky.base.fields["position"].clone()).unwrap();
    assert!(position.valid(), "the icon stays on the page: {position:?}");
    sticky.text = "ܫܠܡܐ".into();
    let id = sticky.base.identity.id.clone();
    edits.accept_sticky(sticky).unwrap();
    assert_eq!(edits.get(&id).unwrap().fields["contents"], "ܫܠܡܐ");
    // Reopened for editing, the same note changes in one undoable step.
    let mut again = NoteDraft::editing(edits.get(&id).unwrap()).unwrap();
    assert_eq!(again.text, "ܫܠܡܐ");
    again.text = "שלום".into();
    edits.accept_sticky(again).unwrap();
    assert_eq!(edits.get(&id).unwrap().fields["contents"], "שלום");
    assert!(edits.undo());
    assert_eq!(edits.get(&id).unwrap().fields["contents"], "ܫܠܡܐ");
    let stroke = edits
        .ink(
            0,
            &[vec![[0.2, 0.3], [0.25, 0.35], [0.3, 0.32]]],
            "#e11d48",
            1.,
            0.9,
        )
        .unwrap();
    let ink = edits.get(&stroke).unwrap();
    assert_eq!(ink.fields["tool"], "draw");
    assert_eq!(ink.fields["strokes"][0].as_array().unwrap().len(), 3);
    assert!((ink.fields["rect"]["height"].as_f64().unwrap() - 0.05).abs() < 1e-9);
    assert!(
        edits
            .ink(0, &[vec![[0.2, 0.3]]], "#e11d48", 1., 0.9)
            .is_err()
    );
}

#[test]
fn a_corner_resizes_labels_and_shapes_and_their_previews_follow_the_label() {
    let mut edits = PilotEdit::new("source.pdf".into(), None);
    let ink = edits
        .ink(
            0,
            &[vec![[0.2, 0.2], [0.3, 0.3], [0.4, 0.2]]],
            "#e11d48",
            1.,
            0.9,
        )
        .unwrap();
    let frame = geometry::Rect {
        left: 0.2,
        top: 0.2,
        width: 0.4,
        height: 0.2,
    };
    assert!(edits.resize(&ink, frame).unwrap());
    let resized = edits.get(&ink).unwrap();
    assert!((resized.fields["rect"]["width"].as_f64().unwrap() - 0.4).abs() < 1e-9);
    // The middle point scales with the box: from half way across to half way across.
    assert!((resized.fields["strokes"][0][1]["x"].as_f64().unwrap() - 0.4).abs() < 1e-9);
    assert!((resized.fields["strokes"][0][1]["y"].as_f64().unwrap() - 0.4).abs() < 1e-9);
    assert!(edits.recolor(&ink, "#3b82f6").unwrap());
    assert_eq!(edits.get(&ink).unwrap().fields["strokeColor"], "#3b82f6");
    assert!(
        !edits.recolor(&ink, "#3b82f6").unwrap(),
        "no command for no change"
    );
    let note = edits
        .create(
            Kind::Note,
            0,
            json!({"contents": "", "position": {"left": 0.5, "top": 0.5, "width": 0.05, "height": 0.05},
                "color": "#f59e0b", "open": false}),
        )
        .unwrap();
    assert!(
        !edits.resize(&note, frame).unwrap(),
        "a note's icon keeps its size"
    );

    // A label's preview counts while the label looks as it did when it was shaped.
    let label = edits
        .create(
            Kind::TextBox,
            0,
            json!({"text": "ܫܠܳܡܳܐ", "rect": {"left": 0.1, "top": 0.1, "width": 0.3, "height": 0.1},
                "fontSize": 12, "rotation": 0, "color": "#111827"}),
        )
        .unwrap();
    assert!(edits.stale_previews());
    let mut shaped = edits.clone();
    shaped.appearances.insert(
        label.clone(),
        Arc::new(Appearance {
            digest: "first".into(),
            document: "pdf".into(),
        }),
    );
    let print = Shaped::Ready(crate::history::semantic::Snapshot::from_entity(
        shaped.get(&label).unwrap(),
    ));
    shaped.shaped.insert(label.clone(), print);
    edits.adopt_previews(&shaped);
    assert!(!edits.stale_previews());
    assert_eq!(edits.appearances()[0].digest, "first");
    assert!(edits.recolor(&label, "#ef4444").unwrap());
    assert!(
        edits.stale_previews(),
        "the recoloured label needs a new preview"
    );
    assert!(edits.appearances().is_empty());
    edits.adopt_previews(&shaped);
    assert!(
        edits.appearances().is_empty(),
        "a preview of the old colour is not taken"
    );
    assert!(edits.undo());
    assert_eq!(
        edits.appearances()[0].digest,
        "first",
        "undo shows the first preview again"
    );
}

#[test]
fn a_placed_image_keeps_its_bytes_and_fits_the_page() {
    let mut edits = PilotEdit::new("source.pdf".into(), None);
    let png = recovery::tests::tiny_png();
    let draft = PilotEdit::image_draft(0, page(), &png).unwrap();
    assert!(!edits.dirty());
    let id = edits.accept_image(draft).unwrap();
    let image = &edits.get(&id).unwrap().fields["image"];
    assert_eq!(image["kind"], "raster");
    assert_eq!(image["mimeType"], "image/png");
    assert_eq!(image["byteLength"], png.len());
    let rect: geometry::Rect =
        serde_json::from_value(edits.get(&id).unwrap().fields["rect"].clone()).unwrap();
    assert!(rect.valid() && rect.width <= 0.5 + 1e-9 && rect.height <= 0.5 + 1e-9);
    let payload = kinds::payload(&[edits.get(&id).unwrap().clone()], &[], &[page()]).unwrap();
    assert_eq!(payload["placedImages"][0]["stableKey"], id.as_str());
    assert_eq!(
        payload["placedImages"][0]["bytesBase64"],
        edits.get(&id).unwrap().image_data_base64().unwrap()
    );
    assert!(PilotEdit::image_draft(0, page(), b"GIF89a not an image").is_err());
}

#[test]
fn style_fields_change_where_the_kind_has_them_and_reach_the_save() {
    let mut edits = PilotEdit::new("source.pdf".into(), None);
    let shape = |tool: &str| {
        json!({"tool": tool, "rect": {"left": 0.1, "top": 0.1, "width": 0.3, "height": 0.2},
            "points": [{"x": 0.1, "y": 0.1}, {"x": 0.4, "y": 0.3}], "strokeColor": "#2563eb",
            "strokeWidth": 2, "fill": null, "opacity": 1})
    };
    let square = edits.create(Kind::Shape, 0, shape("rectangle")).unwrap();
    let line = edits.create(Kind::Shape, 0, shape("line")).unwrap();
    assert!(edits.restyle(&square, "strokeWidth", json!(4.5)).unwrap());
    assert!(edits.restyle(&square, "opacity", json!(0.55)).unwrap());
    assert!(edits.restyle(&square, "fill", json!("#22c55e")).unwrap());
    assert!(
        !edits.restyle(&square, "fill", json!("#22c55e")).unwrap(),
        "no command for no change"
    );
    assert!(
        !edits.restyle(&line, "fill", json!("#22c55e")).unwrap(),
        "a line has no inside"
    );
    assert!(
        !edits.restyle(&square, "color", json!("#000000")).unwrap(),
        "not a style field"
    );
    let payload = kinds::payload(&[edits.get(&square).unwrap().clone()], &[], &[page()]).unwrap();
    let saved = &payload["shapes"]["shapes"][0];
    assert_eq!(saved["fillColor"], "#22c55e");
    assert_eq!(saved["opacity"], 0.55);
    assert_eq!(saved["strokeWidth"], 4.5);
    // Each change is one command.
    assert!(edits.undo());
    assert!(edits.get(&square).unwrap().fields["fill"].is_null());
    let label = edits
        .create(
            Kind::TextBox,
            0,
            json!({"text": "label", "rect": {"left": 0.1, "top": 0.5, "width": 0.3, "height": 0.1},
                "fontSize": 22, "rotation": 0, "color": "#111827"}),
        )
        .unwrap();
    assert!(edits.restyle(&label, "fontSize", json!(23)).unwrap());
    assert!(
        edits.stale_previews(),
        "the larger label needs a new preview"
    );
    assert!(!edits.restyle(&label, "opacity", json!(0.5)).unwrap());
}

#[test]
fn a_shape_read_from_a_file_binds_under_its_shape_key_when_written_again() {
    // A square named by the file (`/NM lane-square`), deleted, saved and brought back by Undo, is created
    // again; the writer reports it under its shape key.
    let square = entity(
        Kind::Shape,
        0,
        None,
        json!({"tool": "rectangle", "strokeColor": "#0000ff", "strokeWidth": 2, "fill": null, "opacity": 1,
            "rect": {"left": 0.5, "top": 0.33, "width": 0.33, "height": 0.17}}),
    );
    let square = Entity {
        identity: EntityIdentity {
            id: "lane-square".into(),
            pdf_ref: None,
        },
        ..square
    };
    let report = json!([{"annotationId": "evb-shape:lane-square", "pdfRef": "20 0 R"}]);
    let bound = bindings(&report, std::slice::from_ref(&square)).unwrap();
    assert_eq!(bound.len(), 1);
    assert_eq!(bound[0].annotation_id, "lane-square");
    assert_eq!(bound[0].pdf_ref, "20 0 R");
    // A note is matched by its identity only.
    let note = Entity {
        kind: Kind::Note,
        ..square
    };
    assert!(bindings(&report, &[note]).is_err());
}

#[test]
fn new_annotations_carry_the_configured_author_into_save_payload() {
    let mut edits = PilotEdit::new("source.pdf".into(), None);
    edits.set_author(Some("Alice Reader".into()));
    let highlight = edits
        .markup(
            "Highlight",
            0,
            page(),
            &[[30., 100., 110., 100., 30., 90., 110., 90.]],
            "#ffd400",
            0.35,
        )
        .unwrap();
    let ink = edits
        .ink(0, &[vec![[0.2, 0.3], [0.4, 0.5]]], "#e11d48", 2.0, 1.0)
        .unwrap();
    let mut sticky = NoteDraft::sticky(0, page(), [200., 118.], "#f59e0b")
        .unwrap()
        .authored(Some("Alice Reader".into()));
    sticky.text = "Note with author".into();
    let sticky_id = sticky.base.identity.id.clone();
    edits.accept_sticky(sticky).unwrap();

    for id in [&highlight, &ink, &sticky_id] {
        assert_eq!(
            edits.get(id).unwrap().author.as_deref(),
            Some("Alice Reader")
        );
    }
    let pending: Vec<Entity> = edits.pending().cloned().collect();
    let payload = kinds::payload(&pending, &[], &[page()]).unwrap();
    assert_eq!(payload["markup"]["hints"][0]["author"], "Alice Reader");
    assert_eq!(payload["markup"]["hints"][0]["createOnly"], true);
    assert_eq!(payload["shapes"]["shapes"][0]["author"], "Alice Reader");
    assert_eq!(payload["notes"][0]["author"], "Alice Reader");
}

/// Builds a JPEG whose stored pixels are the inverse of EXIF `orientation` (1..=8) applied to a
/// canonical 60x100 portrait 4-quadrant test card (TL=Red, TR=Green, BL=Blue, BR=Yellow) with a
/// valid EXIF APP1 orientation tag.
pub(crate) fn exif_oriented_portrait_jpeg(orientation: u8) -> Vec<u8> {
    use image::metadata::Orientation;

    let upright = image::DynamicImage::ImageRgb8(image::RgbImage::from_fn(60, 100, |x, y| {
        match (x >= 30, y >= 50) {
            (false, false) => image::Rgb([235, 20, 20]), // TL: Red
            (true, false) => image::Rgb([20, 225, 20]),  // TR: Green
            (false, true) => image::Rgb([20, 20, 235]),  // BL: Blue
            (true, true) => image::Rgb([235, 235, 20]),  // BR: Yellow
        }
    }));
    let inverse = match orientation {
        1 => Orientation::NoTransforms,
        2 => Orientation::FlipHorizontal,
        3 => Orientation::Rotate180,
        4 => Orientation::FlipVertical,
        5 => Orientation::Rotate90FlipH,
        6 => Orientation::Rotate270,
        7 => Orientation::Rotate270FlipH,
        8 => Orientation::Rotate90,
        _ => unreachable!(),
    };
    let mut stored = upright;
    stored.apply_orientation(inverse);
    let mut raw = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut raw, 98);
    enc.encode_image(&stored).unwrap();
    assert_eq!(&raw[..2], &[0xFF, 0xD8]);
    let mut app1 = Vec::with_capacity(36);
    app1.extend_from_slice(&[0xFF, 0xE1, 0x00, 0x22]);
    app1.extend_from_slice(b"Exif\0\0");
    app1.extend_from_slice(b"II");
    app1.extend_from_slice(&[0x2A, 0x00, 0x08, 0x00, 0x00, 0x00]);
    app1.extend_from_slice(&[0x01, 0x00]);
    app1.extend_from_slice(&[
        0x12,
        0x01,
        0x03,
        0x00,
        0x01,
        0x00,
        0x00,
        0x00,
        orientation,
        0x00,
        0x00,
        0x00,
    ]);
    app1.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]);
    let mut out = Vec::with_capacity(raw.len() + app1.len());
    out.extend_from_slice(&raw[..2]);
    out.extend_from_slice(&app1);
    out.extend_from_slice(&raw[2..]);
    out
}

fn assert_upright_quadrants(img: &image::RgbImage, context: &str) {
    let (w, h) = img.dimensions();
    assert!(
        h > w,
        "{context}: expected portrait output (h > w), got {w}x{h}"
    );
    let sample = |u: f32, v: f32| {
        img.get_pixel((w as f32 * u) as u32, (h as f32 * v) as u32)
            .0
    };
    let tl = sample(0.25, 0.25);
    let tr = sample(0.75, 0.25);
    let bl = sample(0.25, 0.75);
    let br = sample(0.75, 0.75);
    assert!(
        tl[0] > 180 && tl[1] < 80 && tl[2] < 80,
        "{context}: TL must be red, got {tl:?}"
    );
    assert!(
        tr[1] > 180 && tr[0] < 80 && tr[2] < 80,
        "{context}: TR must be green, got {tr:?}"
    );
    assert!(
        bl[2] > 180 && bl[0] < 80 && bl[1] < 80,
        "{context}: BL must be blue, got {bl:?}"
    );
    assert!(
        br[0] > 180 && br[1] > 180 && br[2] < 80,
        "{context}: BR must be yellow, got {br:?}"
    );
}

#[test]
fn placed_image_exif_orientations_preserve_plain_turns_bake_mirrored_and_fit_rotated_pages() {
    use base64::Engine as _;

    for page_rotation in [0u16, 90, 180, 270] {
        let mut p = page();
        p.rotation = page_rotation;
        let (_, pw, ph) = crate::layout::page_transform(p.view_box, p.user_unit, 1., p.rotation);

        for orientation in 1u8..=8 {
            let jpeg = exif_oriented_portrait_jpeg(orientation);
            let draft = PilotEdit::image_draft(0, p, &jpeg).unwrap();
            let rotation = draft.fields["rotation"].as_u64().unwrap() as u16;
            let image_obj = &draft.fields["image"];
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(draft.image_data_base64().unwrap())
                .unwrap();

            let expected_turn = match orientation {
                1 => Some(0),
                3 => Some(180),
                6 => Some(90),
                8 => Some(270),
                _ => None,
            };
            if let Some(turn) = expected_turn {
                assert_eq!(
                    rotation, turn,
                    "orientation {orientation} must start at {turn}°"
                );
                assert_eq!(image_obj["mimeType"], "image/jpeg");
                assert_eq!(
                    bytes, jpeg,
                    "plain turn orientation {orientation} must keep original JPEG bytes"
                );
                // Verify raw stored pixels turned by `rotation` produce upright quadrants.
                let mut decoded = image::load_from_memory(&bytes).unwrap();
                decoded = match rotation {
                    90 => decoded.rotate90(),
                    180 => decoded.rotate180(),
                    270 => decoded.rotate270(),
                    _ => decoded,
                };
                assert_upright_quadrants(
                    &decoded.to_rgb8(),
                    &format!("plain orientation={orientation} page_rot={page_rotation}"),
                );
            } else {
                assert_eq!(
                    rotation, 0,
                    "mirrored orientation {orientation} must bake to rotation 0"
                );
                assert_eq!(image_obj["mimeType"], "image/png");
                let decoded = image::load_from_memory(&bytes).unwrap().to_rgb8();
                assert_upright_quadrants(
                    &decoded,
                    &format!("mirrored orientation={orientation} page_rot={page_rotation}"),
                );
            }

            // Displayed footprint fits within half the turned page and preserves portrait 60:100 ratio.
            let frame = kinds::handles::Frame::of(&draft, p).unwrap();
            let visible = frame.visible();
            assert!(
                visible.width <= 0.5 + 1e-6 && visible.height <= 0.5 + 1e-6,
                "orientation {orientation} page_rot {page_rotation} exceeds half-page: {visible:?}"
            );
            assert!(
                visible.left >= -1e-6
                    && visible.top >= -1e-6
                    && visible.left + visible.width <= 1.0 + 1e-6
                    && visible.top + visible.height <= 1.0 + 1e-6,
                "orientation {orientation} page_rot {page_rotation} out of page: {visible:?}"
            );
            let aspect = (visible.width * pw) / (visible.height * ph);
            assert!(
                (aspect - 0.6).abs() < 1e-4,
                "orientation {orientation} page_rot {page_rotation} aspect={aspect} (expected 0.6)"
            );
        }
    }
}

#[test]
fn prepare_image_converts_webp_to_png_and_draft_clamps_clicked_point_inside_page() {
    use base64::Engine as _;

    let pixels = image::RgbaImage::from_fn(80, 40, |x, _| {
        if x < 40 {
            image::Rgba([220, 30, 30, 255])
        } else {
            image::Rgba([30, 30, 220, 255])
        }
    });
    let mut webp = Vec::new();
    pixels
        .write_to(
            &mut std::io::Cursor::new(&mut webp),
            image::ImageFormat::WebP,
        )
        .unwrap();
    let prepared = super::prepare_image(&webp).expect("WebP must be accepted");
    assert_eq!(prepared.rotation, 0);
    assert_eq!(prepared.raster["mimeType"], "image/png");
    assert_eq!(prepared.raster["width"], 80);
    assert_eq!(prepared.raster["height"], 40);
    let png_bytes = base64::engine::general_purpose::STANDARD
        .decode(prepared.raster["dataBase64"].as_str().unwrap())
        .unwrap();
    let decoded = image::load_from_memory(&png_bytes).unwrap().to_rgba8();
    assert_eq!(decoded.get_pixel(10, 20).0, [220, 30, 30, 255]);
    assert_eq!(decoded.get_pixel(60, 20).0, [30, 30, 220, 255]);

    for format in [
        image::ImageFormat::Tiff,
        image::ImageFormat::Gif,
        image::ImageFormat::Bmp,
    ] {
        let mut bytes = Vec::new();
        image::DynamicImage::from(pixels.clone())
            .write_to(&mut std::io::Cursor::new(&mut bytes), format)
            .unwrap();
        let other = super::prepare_image(&bytes).unwrap_or_else(|e| panic!("{format:?}: {e}"));
        assert_eq!(other.raster["mimeType"], "image/png");
        assert_eq!(other.raster["width"], 80);
    }
    for bytes in [b"GIF89a not an image".as_slice(), b"", b"%PDF-1.7"] {
        let err = super::prepare_image(bytes).err().unwrap();
        assert_eq!(err.message, super::ACCEPTED_IMAGES);
    }

    // Interior clicked point centres the draft there on the clicked page.
    let p = page();
    let at_interior = [90.0, 75.0];
    let interior = PilotEdit::image_draft_from_prepared(1, p, prepared, Some(at_interior));
    assert_eq!(interior.page_index, 1);
    let frame = kinds::handles::Frame::of(&interior, p).unwrap();
    let [mx, my] = geometry::marker_point(p, at_interior);
    assert!((frame.rect.left + frame.rect.width * 0.5 - mx).abs() < 1e-6);
    assert!((frame.rect.top + frame.rect.height * 0.5 - my).abs() < 1e-6);

    // Corner click with a 90°-rotated portrait EXIF-6 photo clamps visible footprint inside page.
    let portrait = super::prepare_image(&exif_oriented_portrait_jpeg(6)).unwrap();
    assert_eq!(portrait.rotation, 90);
    let clamped = PilotEdit::image_draft_from_prepared(0, p, portrait, Some([12.0, 118.0]));
    let visible = kinds::handles::Frame::of(&clamped, p).unwrap().visible();
    assert!(
        visible.left >= -1e-6
            && visible.top >= -1e-6
            && visible.left + visible.width <= 1.0 + 1e-6
            && visible.top + visible.height <= 1.0 + 1e-6,
        "clamped EXIF-6 draft must stay inside page bounds: {visible:?}"
    );
}

/// A PNG too varied to pack: its cut end is missing pixels.
pub(super) fn noise_png() -> Vec<u8> {
    let mut png = Vec::new();
    image::RgbaImage::from_fn(64, 48, |x, y| {
        let n = (x * 7919 + y * 104_729).wrapping_mul(2_654_435_761);
        image::Rgba([(n >> 24) as u8, (n >> 16) as u8, (n >> 8) as u8, 255])
    })
    .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
    .unwrap();
    png
}

/// Save refuses these pictures, and with them every other change of the document.
#[test]
fn a_picture_save_cannot_write_is_refused_or_written_anew_when_it_is_placed() {
    use base64::Engine as _;
    let whole = noise_png();
    let placed = |bytes: &[u8]| {
        super::prepare_image(bytes).map(|prepared| {
            let raster = prepared.raster;
            assert_eq!(raster["mimeType"], "image/png");
            base64::engine::general_purpose::STANDARD
                .decode(raster["dataBase64"].as_str().unwrap())
                .unwrap()
        })
    };
    assert_eq!(placed(&whole).unwrap(), whole, "a whole PNG stays as it is");

    let cut = placed(&whole[..whole.len() / 2]);
    assert!(cut.is_err(), "a PNG without its lower half was placed");
    let mut changed = whole.clone();
    changed[whole.len() / 2] ^= 0x55;
    assert!(
        placed(&changed).is_err(),
        "a PNG with changed bytes was placed"
    );

    assert!(
        placed(&whole[..whole.len() - 12]).is_err(),
        "a PNG without the mark of its end was placed"
    );

    // Save writes grey and RGB JPEGs only. Print work often has CMYK ones.
    let picture = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/images/cmyk.jpg"
    ))
    .unwrap();
    let cmyk = super::prepare_image(&picture).unwrap();
    assert_eq!(cmyk.raster["mimeType"], "image/png");
    let [r, g, b, _] = image::load_from_memory(
        &base64::engine::general_purpose::STANDARD
            .decode(cmyk.raster["dataBase64"].as_str().unwrap())
            .unwrap(),
    )
    .unwrap()
    .to_rgba8()
    .get_pixel(8, 4)
    .0;
    assert!(r > 180 && g < 80 && b < 80, "red became {r} {g} {b}");
}

#[test]
fn an_icon_is_placed_as_its_largest_picture() {
    use base64::Engine as _;
    let pictures = [16_u32, 48].map(|side| {
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(side, side, image::Rgba([10, 4 * side as u8, 30, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        (side as u8, png)
    });
    let mut icon = vec![0, 0, 1, 0, pictures.len() as u8, 0];
    let mut at = icon.len() + 16 * pictures.len();
    for (side, png) in &pictures {
        icon.extend([*side, *side, 0, 0, 1, 0, 32, 0]);
        icon.extend((png.len() as u32).to_le_bytes());
        icon.extend((at as u32).to_le_bytes());
        at += png.len();
    }
    icon.extend(pictures.iter().flat_map(|(_, png)| png));

    let prepared = super::prepare_image(&icon);
    assert!(prepared.is_ok(), "{:?}", prepared.err());
    let raster = prepared.unwrap().raster;
    assert_eq!(raster["mimeType"], "image/png");
    let png = base64::engine::general_purpose::STANDARD
        .decode(raster["dataBase64"].as_str().unwrap())
        .unwrap();
    let shown = image::load_from_memory(&png).unwrap().to_rgba8();
    assert_eq!(shown.dimensions(), (48, 48));
    assert_eq!(shown.get_pixel(20, 20).0, [10, 192, 30, 255]);
}

/// The largest picture counts, not the one with the most colours. A depth of 0 is unknown.
#[test]
fn an_icon_is_placed_as_its_largest_picture_at_any_colour_depth() {
    use base64::Engine as _;
    // A picture without its file header: rows of palette indexes or BGRA, then the transparency mask.
    let bitmap = |side: u32, bits: u16| {
        let mut out = Vec::new();
        out.extend(40_u32.to_le_bytes());
        out.extend(side.to_le_bytes());
        out.extend((2 * side).to_le_bytes());
        out.extend(1_u16.to_le_bytes());
        out.extend(bits.to_le_bytes());
        out.extend([0; 24]);
        if bits == 8 {
            out.extend([30, 192, 10, 0].repeat(256));
            out.extend(vec![0; (side * side) as usize]);
        } else {
            out.extend([255, 0, 0, 255].repeat((side * side) as usize));
        }
        out.extend(vec![0; (side.div_ceil(32) * 4 * side) as usize]);
        out
    };
    let png = |side: u32| {
        let mut out = Vec::new();
        image::RgbImage::from_pixel(side, side, image::Rgb([10, 192, 30]))
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    };
    for (case, large, entry_depth, data) in [
        ("48 px with 8 bits", 48, 8, bitmap(48, 8)),
        ("256 px of unknown depth", 256, 0, png(256)),
    ] {
        let pictures = [(large, entry_depth, data), (16, 32, bitmap(16, 32))];
        let mut icon = vec![0, 0, 1, 0, pictures.len() as u8, 0];
        let mut at = icon.len() + 16 * pictures.len();
        for (side, depth, data) in &pictures {
            // 256 does not fit a byte: it is written as 0.
            icon.extend([*side as u8, *side as u8, 0, 0, 1, 0, *depth, 0]);
            icon.extend((data.len() as u32).to_le_bytes());
            icon.extend((at as u32).to_le_bytes());
            at += data.len();
        }
        icon.extend(pictures.iter().flat_map(|(.., data)| data));

        let prepared = super::prepare_image(&icon);
        assert!(prepared.is_ok(), "{case}: {:?}", prepared.err());
        let png = base64::engine::general_purpose::STANDARD
            .decode(prepared.unwrap().raster["dataBase64"].as_str().unwrap())
            .unwrap();
        let shown = image::load_from_memory(&png).unwrap().to_rgba8();
        assert_eq!(shown.dimensions(), (large, large), "{case}");
        assert_eq!(shown.get_pixel(5, 5).0, [10, 192, 30, 255], "{case}");
    }
}

#[test]
fn an_svg_is_placed_at_its_own_size_with_the_pixels_to_enlarge_it() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"><rect width="40" height="20" fill="#0a0"/></svg>"##;
    let p = page();
    let draft = PilotEdit::image_draft(0, p, svg).unwrap();
    assert_eq!(draft.fields["image"]["mimeType"], "image/png");
    assert_eq!(draft.fields["image"]["width"], 2048);
    let mut png = Vec::new();
    image::DynamicImage::new_rgba8(40, 20)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let same_size = PilotEdit::image_draft(0, p, &png).unwrap();
    for side in ["width", "height"] {
        let of = |draft: &Entity| draft.fields["rect"][side].as_f64().unwrap();
        assert!((of(&draft) - of(&same_size)).abs() < 1e-6, "{side}");
    }
    let error = super::prepare_image(b"<svg xmlns='http://www.w3.org/2000/svg'><g>")
        .err()
        .unwrap();
    assert_eq!(error.message, super::ACCEPTED_IMAGES);
    let labelled = b"<svg xmlns='http://www.w3.org/2000/svg'><foreignObject width='9' height='9'><p>A</p></foreignObject></svg>";
    let error = super::prepare_image(labelled).err().unwrap();
    assert_eq!(
        error.user_reason,
        Some(crate::engine::UserReason::ImageHtml)
    );
}

#[test]
fn a_long_thin_svg_keeps_its_proportions() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="8000" height="1"><rect width="8000" height="1"/></svg>"##;
    let page = page();
    let (_, pw, ph) =
        crate::layout::page_transform(page.view_box, page.user_unit, 1., page.rotation);
    let draft = PilotEdit::image_draft(0, page, svg).unwrap();
    let side = |name: &str| draft.fields["rect"][name].as_f64().unwrap();
    let ratio = side("width") * pw / (side("height") * ph);
    assert!((ratio - 8000.).abs() < 1., "{ratio}");
}

#[test]
fn prepare_image_keeps_a_large_jpeg_and_fits_others_to_what_save_takes() {
    // Only the header says how large the picture is, so nothing of that size is decoded here.
    let mut jpeg = exif_oriented_portrait_jpeg(1);
    let frame = jpeg.windows(2).position(|m| m == [0xFF, 0xC0]).unwrap();
    jpeg[frame + 5..frame + 7].copy_from_slice(&12_000_u16.to_be_bytes());
    jpeg[frame + 7..frame + 9].copy_from_slice(&17_000_u16.to_be_bytes());
    let camera = super::prepare_image(&jpeg).unwrap();
    assert_eq!(camera.raster["mimeType"], "image/jpeg");
    assert_eq!(camera.raster["width"], 17_000);

    // A side above Save's: fewer pixels, the same size on the page.
    let mut tiff = std::io::Cursor::new(Vec::new());
    image::GrayImage::new(40_000, 20)
        .write_to(&mut tiff, image::ImageFormat::Tiff)
        .unwrap();
    let wide = super::prepare_image(tiff.get_ref()).unwrap();
    assert_eq!(wide.raster["width"], 32_768);
    assert_eq!(wide.raster["height"], 16);
    assert_eq!(wide.size, [40_000., 20.]);

    // A GIF of 32,768 x 32,768 pixels with one 1 x 1 frame: a few bytes that would unpack to 4 GB.
    let mut gif = b"GIF89a".to_vec();
    gif.extend([
        0x00, 0x80, 0x00, 0x80, 0x80, 0x00, 0x00, 0, 0, 0, 255, 255, 255,
    ]);
    gif.extend([0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44, 0x01, 0, 0x3B]);
    let error = super::prepare_image(&gif).err().unwrap();
    assert_eq!(error.message, "This image is too large to place.");
}

/// The fixture as another program could rewrite it: the same two pages in form, other words on them.
fn other_program_pdf() -> Vec<u8> {
    let mut bytes = std::fs::read("tests/fixtures/print/marked-two-page.pdf").unwrap();
    for start in 0..bytes.len() {
        if bytes[start..].starts_with(b"(PAGE ") {
            bytes[start + 1..start + 5].copy_from_slice(b"EVIL");
        }
    }
    bytes.extend(b"% rewritten\n");
    bytes
}

/// How many of the PDF's page contents have the words of the opened file and of the other one.
fn words(path: &Path) -> (usize, usize) {
    let bytes = std::fs::read(path).unwrap();
    let count = |word: &[u8]| {
        bytes
            .windows(word.len())
            .filter(|found| *found == word)
            .count()
    };
    (count(b"(PAGE "), count(b"(EVIL "))
}

fn has_note(path: &Path) -> bool {
    let entities = PilotEdit::read_annotations(path).unwrap();
    entities
        .iter()
        .any(|entity| entity.fields.get("contents") == Some(&json!("Mine")))
}

/// Whether the store holds the opened bytes. Only a disk that shares blocks gives that at the first edit.
fn copied(edits: &PilotEdit) -> bool {
    let slot = edits.document.directory.lock().unwrap();
    slot.as_ref()
        .is_some_and(|directory| directory.baseline_copy().is_some())
}

#[test]
fn two_fitting_copies_do_not_pay_for_allocated_bytes_twice() {
    fn room(dir: &Path, requested: u64) -> bool {
        let used: u64 = ["one", "two"]
            .iter()
            .filter_map(|name| dir.join(name).metadata().ok())
            .map(|meta| meta.len())
            .sum();
        used + requested <= 41 << 20
    }
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("document");
    std::fs::create_dir(&dir).unwrap();
    let source = dir.join("source");
    File::create_new(&source)
        .unwrap()
        .set_len(20 << 20)
        .unwrap();
    let fact = store::witness::path_fact(&source).unwrap().unwrap();
    let one = dir.join("one");
    let two = dir.join("two");
    let first = copy_version(&source, &fact, None, &one, room, || {
        if one.metadata().unwrap().len() == 8 << 20 {
            assert_eq!(
                copy_version(&source, &fact, None, &two, room, || true).unwrap(),
                CopyAttempt::Copied
            );
        }
        true
    })
    .unwrap();
    assert_eq!(first, CopyAttempt::Copied);
    for target in [one, two] {
        assert_eq!(target.metadata().unwrap().len(), 20 << 20);
    }
}

#[test]
fn a_private_copy_stops_if_another_writer_uses_the_reserve() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("book.pdf");
    let target = root.path().join("private.pdf");
    let length = 18 << 20;
    File::create_new(&source).unwrap().set_len(length).unwrap();
    let baseline = store::witness::path_fact(&source).unwrap().unwrap();
    // Another writer consumes the spare space as soon as this copy starts.
    let copied = copy_version(
        &source,
        &baseline,
        None,
        &target,
        |dir, _| !dir.join("private.pdf").exists(),
        || true,
    )
    .unwrap();
    assert_eq!(copied, CopyAttempt::Interrupted);
    assert!(target.metadata().unwrap().len() < length);
}

#[test]
fn a_private_copy_stops_if_two_files_would_spend_the_same_space() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("one-document");
    let other = root.path().join("another-document");
    std::fs::create_dir(&dir).unwrap();
    std::fs::create_dir(&other).unwrap();
    let source = dir.join("book.pdf");
    std::fs::write(&source, b"123456").unwrap();
    let baseline = store::witness::path_fact(&source).unwrap().unwrap();
    let room = |_: &Path, bytes| bytes <= 10;
    let second =
        || copy_version(&source, &baseline, None, &other.join("two"), room, || true).unwrap();
    let first = copy_version(&source, &baseline, None, &dir.join("one"), room, || {
        assert_eq!(
            second(),
            CopyAttempt::NoRoom,
            "both copies consumed the same free space"
        );
        false
    })
    .unwrap();
    assert_eq!(first, CopyAttempt::Stopped);
    assert_eq!(
        second(),
        CopyAttempt::Copied,
        "cancellation must return the space"
    );
}

/// How the first edit's private copy came to be.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Copy {
    Cloned,
    Background,
    /// The disk cannot clone and has no room.
    Absent,
}

/// A document with one stored note, and the store directory it is in.
fn with_stored_note(root: &Path, copy: Copy) -> (PathBuf, Store, PilotEdit) {
    stored_note_with_size(root, copy, None)
}

fn stored_note_with_size(
    root: &Path,
    copy: Copy,
    size: Option<u64>,
) -> (PathBuf, Store, PilotEdit) {
    crate::store::fsio::NO_CLONE.set(copy != Copy::Cloned);
    let source = root.join("open.pdf");
    std::fs::write(&source, b"%PDF-1.7\nthe opened version\n").unwrap();
    if let Some(size) = size {
        File::options()
            .write(true)
            .open(&source)
            .unwrap()
            .set_len(size)
            .unwrap();
    }
    let store = Store::open(&root.join("store")).unwrap();
    let mut edits = PilotEdit::new(source.clone(), Some(store.clone()));
    let revision = engine::file_revision(&source).unwrap();
    edits.import(vec![], &revision).unwrap();
    let page = PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let mut note = NoteDraft::sticky(1, page, [80., 700.], "#ffd400").unwrap();
    note.text = "Mine".into();
    edits.accept_sticky(note).unwrap();
    let permit = Arc::new(());
    edits
        .clone()
        .store_drafts(&revision, &Default::default(), &Arc::downgrade(&permit))
        .unwrap();
    if copy != Copy::Cloned {
        assert!(!copied(&edits));
        if copy == Copy::Background {
            edits.keep_copy_with(&mut Default::default(), |_, _| true, |_| None);
            assert!(copied(&edits));
        }
    }
    crate::store::fsio::NO_CLONE.set(false);
    (source, store, edits)
}

/// Whether this disk shares blocks: a clone cannot be tested elsewhere.
fn clones(root: &Path) -> bool {
    let from = root.join("clone-from");
    std::fs::write(&from, b"bytes").unwrap();
    crate::store::fsio::clone_new_working(&from, &root.join("clone-to")).is_ok()
}

/// Leaves the record as versions wrote it that did not describe the opened file.
fn as_an_older_version(store: &Store, id: &str) {
    let directory = DocumentDirectory::open(store, id).unwrap();
    assert!(directory.snapshot().needs_proof());
    let path = directory.path("manifest.json");
    drop(directory);
    let mut record: serde_json::Map<String, Value> =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    record.remove("evbNeedsProof").unwrap();
    std::fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
}

fn touch(path: &Path) {
    let later = SystemTime::now() + std::time::Duration::from_secs(60);
    let file = File::options().write(true).open(path).unwrap();
    file.set_modified(later).unwrap();
}

/// Track F: a file only touched, or rewritten with its own bytes, is no conflict. The private copy
/// tells it from one with other bytes of the same length; without a copy the answer stays "changed".
#[test]
fn the_private_copy_tells_a_touched_file_from_a_changed_one() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Other {
        Touched,
        SameBytes,
        Rewritten,
        Renamed,
        Deleted,
    }
    let root = crate::store::testing::scratch("private-copy");
    let clones = clones(&root);
    for copy in [Copy::Cloned, Copy::Background, Copy::Absent] {
        if copy == Copy::Cloned && !clones {
            continue;
        }
        for other in [
            Other::Touched,
            Other::SameBytes,
            Other::Rewritten,
            Other::Renamed,
            Other::Deleted,
        ] {
            let case = format!("{copy:?} {other:?}");
            let dir = root.join(&case);
            std::fs::create_dir(&dir).unwrap();
            let (source, _, edits) = with_stored_note(&dir, copy);
            assert_eq!(copied(&edits), copy != Copy::Absent, "{case}");
            let opened = std::fs::read(&source).unwrap();
            let changed = [&opened[..opened.len() - 1], b"!"].concat();
            match other {
                Other::Touched => {}
                Other::SameBytes => std::fs::write(&source, &opened).unwrap(),
                Other::Rewritten => std::fs::write(&source, &changed).unwrap(),
                Other::Renamed => {
                    let next = dir.join("next.pdf");
                    std::fs::write(&next, &changed).unwrap();
                    std::fs::rename(&next, &source).unwrap();
                }
                Other::Deleted => std::fs::remove_file(&source).unwrap(),
            }
            if other != Other::Deleted {
                touch(&source);
            }
            let mut slot = edits.document.directory.lock().unwrap();
            let directory = slot.as_mut().unwrap();
            let same = matches!(other, Other::Touched | Other::SameBytes);
            assert_eq!(
                edits.document.destination(directory).unwrap().is_some(),
                same && copy != Copy::Absent,
                "{case}"
            );
            // The edits stay on the opened pages, or say that these are gone.
            match edits.document.base(directory, None) {
                Ok(base) => assert_eq!(std::fs::read(&base.path).unwrap(), opened, "{case}"),
                Err(error) => assert!(
                    copy == Copy::Absent && !matches!(other, Other::Renamed | Other::Deleted),
                    "{case}: {error}"
                ),
            }
            assert!(!directory.snapshot().needs_publication(), "{case}");
            if same && copy != Copy::Absent {
                // The store's own check of the next Save agrees.
                let baseline = directory.snapshot().baseline.clone().unwrap();
                assert!(store::witness::holds_version(&source, &baseline), "{case}");
            }
            drop(slot);
            assert_eq!(
                edits.working().is_some(),
                !same && copy != Copy::Absent,
                "{case}"
            );
            let folder = edits.directory_id().unwrap();
            edits.retire(true).unwrap();
            assert!(
                !dir.join("store/documents").join(folder).exists(),
                "{case}: the copy goes with the document"
            );
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn ocr_records_only_a_lasting_baseline_approval() {
    use store::drill::testing;
    for (weak, retimed) in [(false, false), (false, true), (true, true)] {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("book.pdf");
        let candidate = root.path().join("recognized.pdf");
        std::fs::write(&source, ORIGINAL).unwrap();
        std::fs::write(&candidate, b"%PDF-1.7 recognized\n%%EOF\n").unwrap();
        if weak {
            testing::on(
                "change-time",
                || Err(std::io::ErrorKind::Unsupported.into()),
            );
        } else {
            testing::let_time_pass();
        }
        let edits = PilotEdit::new(
            source.clone(),
            Some(Store::open(&root.path().join("store")).unwrap()),
        );
        edits.remember_content(u64::MAX);
        let revision = engine::file_revision(&source).unwrap();
        let basis = edits.ocr_basis().unwrap();
        basis.pin(|| true).unwrap();
        if retimed {
            File::options()
                .write(true)
                .open(&source)
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(100))
                .unwrap();
        }
        let expected = witness::Seen::at_path(&source, false)
            .unwrap()
            .unwrap()
            .lasting();
        assert_eq!(expected.is_none(), weak);
        let adopted = edits.adopt_ocr(&basis, &revision, &candidate, &NoteDrafts::new(), &|| false);
        testing::clear();
        adopted.unwrap();
        let slot = edits.document.hold();
        let manifest = slot.as_ref().unwrap().snapshot();
        assert_eq!(
            manifest
                .extra
                .get("evbBaselineApproval")
                .and_then(serde_json::Value::as_str),
            expected.as_deref()
        );
    }
}

#[test]
fn save_reuses_only_a_lasting_read() {
    use store::{drill::testing, witness::first_look};
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("proof.pdf");
    std::fs::write(&path, ORIGINAL).unwrap();
    testing::on(
        "change-time",
        || Err(std::io::ErrorKind::Unsupported.into()),
    );
    let missing = first_look(&path).unwrap().still_at(&path);
    testing::clear();
    testing::slow_clock();
    let recent = first_look(&path).unwrap().still_at(&path);
    testing::clear();
    testing::let_time_pass();
    let stable = first_look(&path).unwrap().still_at(&path);
    testing::clear();
    assert!(missing.is_none(), "missing change time");
    assert!(recent.is_none(), "still within the clock step");
    assert_eq!(
        stable,
        Some(content(&mut File::open(&path).unwrap()).unwrap())
    );
}

#[test]
fn the_window_can_take_the_directory_while_save_reads_its_opening_proof() {
    save_while_reading_proof(false);
    save_while_reading_proof(true);
}

fn save_while_reading_proof(target_appears: bool) {
    use std::sync::mpsc::sync_channel;
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("book.pdf");
    let target = root.path().join("saved.pdf");
    std::fs::write(&source, ORIGINAL).unwrap();
    let revision = engine::file_revision(&source).unwrap();
    let mut edits = PilotEdit::new(
        source.clone(),
        Some(Store::open(&root.path().join("store")).unwrap()),
    );
    edits.import(vec![], &revision).unwrap();
    store::fsio::NO_CLONE.set(true);
    ensure_directory(
        &mut edits.document.hold(),
        &edits.document,
        &source,
        &revision,
    )
    .unwrap();
    store::fsio::NO_CLONE.set(false);
    let ticket = edits
        .begin_save_with_options(
            Some(&target),
            Expected::Missing,
            &revision,
            Arc::from([]),
            false,
            false,
        )
        .unwrap();
    let (started, reading) = sync_channel(0);
    let (resume, paused) = sync_channel(0);
    let worker = std::thread::spawn(move || {
        store::drill::testing::let_time_pass();
        let mut first = true;
        store::drill::testing::on("whole-read", move || {
            if std::mem::take(&mut first) {
                started.send(()).unwrap();
                paused.recv().unwrap();
            }
            Ok(())
        });
        ticket.run()
    });
    reading.recv().expect("Save did not read the original");
    let available = edits.document.directory.try_lock().is_ok();
    if target_appears {
        std::fs::write(&target, b"another writer").unwrap();
    }
    resume.send(()).unwrap();
    let result = edits.finish_save(worker.join().unwrap());
    if target_appears {
        assert!(result.is_err());
        assert_eq!(std::fs::read(target).unwrap(), b"another writer");
    } else {
        result.unwrap();
        assert_eq!(std::fs::read(target).unwrap(), ORIGINAL);
    }
    assert!(available, "Save held the directory during the source read");
}

/// Where the disk cannot share blocks no copy of the opened bytes is left once they are replaced. The store
/// still knows them, also after a restart, so Save keeps what another program wrote with the same time.
#[test]
fn a_save_without_a_private_copy_keeps_a_change_no_metadata_shows() {
    use crate::store::directory::{Change, Mutation, SaveOptions, SaveResult, Source};
    let root = tempfile::tempdir().unwrap();
    for (foreign, restart) in [(false, false), (true, false), (true, true)] {
        let case = format!("foreign {foreign}, restart {restart}");
        let dir = root.path().join(&case);
        std::fs::create_dir(&dir).unwrap();
        let (source, store, edits) = with_stored_note(&dir, Copy::Absent);
        crate::store::fsio::NO_CLONE.set(true);
        let id = edits.directory_id().unwrap();
        let mut slot = edits.document.directory.lock().unwrap();
        let directory = slot.as_mut().unwrap();
        drop(edits.document.base(directory, None).unwrap());
        directory
            .mutate(
                None,
                Mutation::new(Change::Rewrite {
                    source: Source::Bytes(b"%PDF-1.7\nwith the note\n"),
                    imported: false,
                    open_only: false,
                    destination: None,
                }),
            )
            .unwrap();
        let mut changed = std::fs::read(&source).unwrap();
        if foreign {
            changed[10] ^= 1;
            let fact = store::witness::path_fact(&source).unwrap();
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .open(&source)
                .unwrap();
            let modified = file.metadata().unwrap().modified().unwrap();
            std::io::Write::write_all(&mut file, &changed).unwrap();
            file.set_modified(modified).unwrap();
            drop(file);
            assert_eq!(store::witness::path_fact(&source).unwrap(), fact);
        }
        if restart {
            *slot = None;
            *slot = Some(DocumentDirectory::open(&store, &id).unwrap());
        }
        let directory = slot.as_mut().unwrap();
        let expected = directory.state().current.map(|current| current.id);
        let saved = directory.save(SaveOptions {
            expected,
            ..SaveOptions::default()
        });
        crate::store::fsio::NO_CLONE.set(false);
        if foreign {
            assert!(
                matches!(saved.unwrap(), SaveResult::Conflict { .. }),
                "{case}"
            );
            assert_eq!(std::fs::read(&source).unwrap(), changed, "{case}");
        } else {
            assert!(
                matches!(
                    saved.unwrap(),
                    SaveResult::Saved {
                        kept_original: None,
                        ..
                    }
                ),
                "{case}"
            );
            assert_eq!(
                std::fs::read(&source).unwrap(),
                b"%PDF-1.7\nwith the note\n",
                "{case}"
            );
        }
    }
}

fn replace_preserving_time(source: &Path, bytes: &[u8]) {
    let next = source.with_extension("next");
    std::fs::write(&next, bytes).unwrap();
    File::options()
        .write(true)
        .open(&next)
        .unwrap()
        .set_modified(source.metadata().unwrap().modified().unwrap())
        .unwrap();
    std::fs::rename(next, source).unwrap();
}

#[test]
fn same_time_renumbered_replacement_preserves_save_as_and_recovery() {
    use store::drill::testing;
    use store::publication::Destination;
    for whole_hash in [false, true] {
        for plain_save_first in [false, true] {
            let case = format!("whole_hash {whole_hash}, plain_save_first {plain_save_first}");
            let root = tempfile::tempdir().unwrap();
            let source = root.path().join("book.pdf");
            let target = root.path().join("rescue.pdf");
            std::fs::write(&source, ORIGINAL).unwrap();
            let store = Store::open(&root.path().join("store")).unwrap();
            let revision = engine::file_revision(&source).unwrap();
            testing::stop_clock();
            let mut edits = PilotEdit::new(source.clone(), Some(store.clone()));
            if whole_hash {
                edits.remember_content(u64::MAX);
            } else {
                edits.remember_sample(0);
            }
            edits.import(vec![], &revision).unwrap();
            edits.unpublished = true;
            testing::clear();

            let mut other = ORIGINAL.to_vec();
            other[10] ^= 1;
            replace_preserving_time(&source, &other);
            assert_eq!(engine::file_revision(&source).unwrap(), revision);

            store::fsio::NO_CLONE.set(true);
            testing::take_read();
            {
                let mut slot = edits.document.directory.lock().unwrap();
                let directory =
                    ensure_directory(&mut slot, &edits.document, &source, &revision).unwrap();
                assert_eq!(
                    testing::take_read(),
                    0,
                    "{case}: no full read before first Save"
                );
                let (judged, _, metadata_only) = directory.judge_destination_to_show().unwrap();
                assert!(
                    !metadata_only,
                    "{case}: replacement matched on metadata alone"
                );
                assert!(
                    !matches!(judged, Destination::Same(_)),
                    "{case}: replacement must not recover as Same: {judged:?}"
                );
            }
            if plain_save_first {
                // Plain Save must refuse to overwrite the replacement.
                let plain = edits.save(None, &revision, &[]);
                assert!(
                    plain.is_err(),
                    "{case}: plain Save overwrote replacement: {plain:?}"
                );
                assert_eq!(std::fs::read(&source).unwrap(), other);
            }
            // Save As must rescue the opened original bytes via the open handle.
            let rescued = edits.save(Some(&target), &revision, &[]);
            store::fsio::NO_CLONE.set(false);
            assert!(
                matches!(rescued, Ok(Saved::Done)),
                "{case}: Save As should rescue opened bytes: {rescued:?}"
            );
            assert_eq!(std::fs::read(&target).unwrap(), ORIGINAL);
            assert_eq!(std::fs::read(&source).unwrap(), other);
        }
    }
}

#[test]
fn disk_retry_allows_save_after_an_identical_replacement_or_attribute_change() {
    use store::drill::testing;
    for replace in [false, true] {
        for save_as in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let source = root.path().join("book.pdf");
            let target = root.path().join("copy.pdf");
            std::fs::write(&source, ORIGINAL).unwrap();
            let store = Store::open(&root.path().join("store")).unwrap();
            let revision = engine::file_revision(&source).unwrap();
            testing::stop_clock();
            let mut edits = PilotEdit::new(source.clone(), Some(store));
            edits.remember_sample(0);
            edits.import(vec![], &revision).unwrap();
            edits.unpublished = true;
            testing::clear();
            if replace {
                replace_preserving_time(&source, ORIGINAL);
            }
            store::fsio::NO_CLONE.set(true);
            let saved = edits.save(save_as.then_some(target.as_path()), &revision, &[]);
            store::fsio::NO_CLONE.set(false);
            assert!(
                saved.is_ok(),
                "replace {replace}, save_as {save_as}: {saved:?}"
            );
            assert_eq!(
                std::fs::read(if save_as { target } else { source }).unwrap(),
                ORIGINAL
            );
        }
    }
}

#[test]
#[ignore = "requires evb-engine beside the test executable"]
fn save_checks_the_selected_file_and_keeps_opening_evidence_on_a_weak_clock() {
    use store::drill::testing;
    for swap in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("book.pdf");
        let target = root.path().join("saved.pdf");
        std::fs::copy("tests/fixtures/print/marked-two-page.pdf", &source).unwrap();
        let revision = engine::file_revision(&source).unwrap();
        let boxes = recovery::pages(&source);
        let pages = [boxes(0).unwrap(), boxes(1).unwrap()];
        let store = Store::open(&root.path().join("store")).unwrap();
        if !swap {
            testing::on(
                "change-time",
                || Err(std::io::ErrorKind::Unsupported.into()),
            );
        }
        let mut edits = PilotEdit::new(source.clone(), Some(store));
        edits
            .import(PilotEdit::read_annotations(&source).unwrap(), &revision)
            .unwrap();
        if swap {
            let path = source.clone();
            testing::on("save-destination-selected", move || {
                let other = path.with_extension("replacement");
                std::fs::write(&other, other_program_pdf())?;
                std::fs::rename(other, &path)
            });
        } else {
            edits.remember_content(u64::MAX);
            touch(&source);
        }
        let mut note = NoteDraft::sticky(1, pages[1], [80., 700.], "#ffd400").unwrap();
        note.text = "Mine".into();
        edits.accept_sticky(note).unwrap();
        store::fsio::NO_CLONE.set(true);
        let result = edits.save(swap.then_some(target.as_path()), &revision, &pages);
        store::fsio::NO_CLONE.set(false);
        testing::clear();
        if swap {
            assert_eq!(std::fs::read(&source).unwrap(), other_program_pdf());
            assert!(
                result.is_err() && edits.dirty() && !target.exists(),
                "{result:?}"
            );
            let slot = edits.document.hold();
            assert!(slot.as_ref().unwrap().snapshot().opened_content().is_none());
        } else {
            assert!(result.is_ok(), "{result:?}");
            assert_eq!(words(&source), (2, 0));
            assert!(has_note(&source));
        }
    }
}

#[test]
#[ignore = "requires evb-engine beside the test executable"]
fn save_as_refuses_an_engine_result_after_the_original_returns_with_another_time() {
    use store::drill::testing;
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("book.pdf");
    let target = root.path().join("rescue.pdf");
    let original = std::fs::read("tests/fixtures/print/marked-two-page.pdf").unwrap();
    std::fs::write(&source, &original).unwrap();
    let revision = engine::file_revision(&source).unwrap();
    let boxes = recovery::pages(&source);
    let pages = [boxes(0).unwrap(), boxes(1).unwrap()];
    let store = Store::open(&root.path().join("store")).unwrap();
    let mut edits = PilotEdit::new(source.clone(), Some(store));
    edits
        .import(PilotEdit::read_annotations(&source).unwrap(), &revision)
        .unwrap();
    edits.remember_content(u64::MAX);
    let mut note = NoteDraft::sticky(1, pages[1], [80., 700.], "#ffd400").unwrap();
    note.text = "Mine".into();
    edits.accept_sticky(note).unwrap();
    let path = source.clone();
    testing::on("before-engine-input", move || {
        std::fs::write(&path, other_program_pdf())
    });
    let path = source.clone();
    let restored = original.clone();
    testing::on("after-engine-input", move || {
        assert_eq!(words(&path), (0, 2));
        std::fs::write(&path, &restored)?;
        touch(&path);
        Ok(())
    });
    store::fsio::NO_CLONE.set(true);
    let result = edits.save(Some(&target), &revision, &pages);
    store::fsio::NO_CLONE.set(false);
    testing::clear();
    assert_ne!(engine::file_revision(&source).unwrap(), revision);
    assert_eq!(std::fs::read(&source).unwrap(), original);
    assert!(
        result.is_err() && edits.dirty() && !target.exists(),
        "{result:?}"
    );
}

#[test]
fn a_known_digest_detects_a_rewrite_without_a_change_time_before_and_during_save() {
    use store::drill::testing;
    for during in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let (source, _, edits) = with_stored_note(root.path(), Copy::Absent);
        edits.remember_content(u64::MAX);
        assert!(edits.document.content.get().is_some());
        testing::on(
            "change-time",
            || Err(std::io::ErrorKind::Unsupported.into()),
        );
        let mut slot = edits.document.hold();
        let mut base = || edits.document.base(slot.as_mut().unwrap(), None);
        let started = during.then(|| base().unwrap());
        let modified = source.metadata().unwrap().modified().unwrap();
        let mut file = File::options().write(true).open(&source).unwrap();
        std::io::Write::write_all(&mut file, b"OTHER").unwrap();
        file.set_modified(modified).unwrap();
        drop(file);
        let refused = match started {
            Some(input) => input.check().is_err(),
            None => base().is_err(),
        };
        testing::clear();
        assert!(refused, "during Save: {during}");
    }
}

#[test]
fn a_late_worker_does_not_learn_the_rewrite_as_the_opening() {
    use store::drill::testing;
    let root = tempfile::tempdir().unwrap();
    testing::stop_clock();
    let (source, _, edits) = with_stored_note(root.path(), Copy::Absent);
    testing::clear();
    let modified = source.metadata().unwrap().modified().unwrap();
    let mut file = File::options().write(true).open(&source).unwrap();
    std::io::Write::write_all(&mut file, b"OTHER").unwrap();
    file.set_modified(modified).unwrap();
    drop(file);
    edits.remember_content(u64::MAX);
    edits.remember_sample(0);
    assert!(edits.document.content.get().is_none() && edits.document.sample.get().is_none());
}

#[test]
fn first_draft_keeps_known_bytes_without_rereading_a_clone_or_renumbered_file() {
    use store::drill::testing;
    for replaced in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("book.pdf");
        std::fs::write(&source, ORIGINAL).unwrap();
        let revision = engine::file_revision(&source).unwrap();
        let store = Store::open(&root.path().join("store")).unwrap();
        testing::let_time_pass();
        let mut edits = PilotEdit::new(source.clone(), Some(store.clone()));
        edits.import(vec![], &revision).unwrap();
        edits.remember_content(u64::MAX);
        let mut note = NoteDraft::sticky(0, page(), [80., 120.], "#ffd400").unwrap();
        note.text = "Mine".into();
        edits.accept_sticky(note).unwrap();
        if replaced {
            replace_preserving_time(&source, ORIGINAL);
        }
        testing::take_read();
        if !replaced {
            assert!(edits.document.unchanged(&source).is_some());
            drop(edits.document.opened_bytes().unwrap());
        }
        let permit = Arc::new(());
        edits
            .clone()
            .store_drafts(&revision, &Default::default(), &Arc::downgrade(&permit))
            .unwrap();
        assert_eq!(testing::take_read(), 0);
        let id = edits.directory_id().unwrap();
        drop(edits);
        let directory = DocumentDirectory::open(&store, &id).unwrap();
        assert!(directory.snapshot().drafts.is_some());
        if replaced {
            assert!(directory.snapshot().opened_content().is_some());
            assert!(matches!(
                directory.judge_destination_to_show().unwrap().0,
                Destination::Same(_)
            ));
        }
        testing::clear();
    }
}

#[test]
fn disk_retry_a_replacement_during_save_invalidates_the_input() {
    let root = tempfile::tempdir().unwrap();
    let (source, _, edits) = with_stored_note(root.path(), Copy::Absent);
    let mut slot = edits.document.directory.lock().unwrap();
    let base = edits.document.base(slot.as_mut().unwrap(), None).unwrap();
    let mut bytes = std::fs::read(&source).unwrap();
    bytes[10] ^= 1;
    replace_preserving_time(&source, &bytes);
    assert!(base.check().is_err());
}

#[test]
fn disk_retry_rejects_a_same_time_rewrite_before_copy_or_save() {
    use store::drill::testing;
    for proof in ["whole", "sample"] {
        let root = tempfile::tempdir().unwrap();
        testing::stop_clock();
        let (source, _, edits) = with_stored_note(root.path(), Copy::Absent);
        match proof {
            "whole" => edits.remember_content(u64::MAX),
            "sample" => edits.remember_sample(0),
            _ => {}
        }
        testing::clear();
        let modified = source.metadata().unwrap().modified().unwrap();
        let mut file = File::options().write(true).open(&source).unwrap();
        std::io::Write::write_all(&mut file, b"OTHER").unwrap();
        file.set_modified(modified).unwrap();
        drop(file);
        edits.keep_copy_with(&mut Default::default(), |_, _| true, |_| None);
        assert!(!copied(&edits), "{proof}");
        let mut slot = edits.document.directory.lock().unwrap();
        assert!(
            edits.document.base(slot.as_mut().unwrap(), None).is_err(),
            "{proof}"
        );
        assert!(std::fs::read(&source).unwrap().starts_with(b"OTHER"));
    }
}

#[cfg(unix)]
fn change_attribute(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mut mode = path.metadata().unwrap().permissions();
    mode.set_mode(mode.mode() ^ 0o100);
    std::fs::set_permissions(path, mode).unwrap();
}

#[cfg(unix)]
#[test]
fn opening_attribute_change_during_save_keeps_the_verified_input() {
    let root = tempfile::tempdir().unwrap();
    let (source, _, edits) = with_stored_note(root.path(), Copy::Absent);
    edits.remember_content(u64::MAX);
    let mut slot = edits.document.directory.lock().unwrap();
    let base = edits.document.base(slot.as_mut().unwrap(), None).unwrap();
    change_attribute(&source);
    base.check().unwrap();
}

#[cfg(unix)]
#[test]
fn opening_attribute_change_before_first_note_still_allows_large_save_as() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("large.pdf");
    let target = root.path().join("saved.pdf");
    std::fs::write(&source, ORIGINAL).unwrap();
    File::options()
        .write(true)
        .open(&source)
        .unwrap()
        .set_len(65 << 20)
        .unwrap();
    let revision = engine::file_revision(&source).unwrap();
    let mut edits = PilotEdit::new(
        source.clone(),
        Some(Store::open(&root.path().join("store")).unwrap()),
    );
    edits.remember_sample(64 << 20);
    change_attribute(&source);
    edits.import(vec![], &revision).unwrap();
    edits.unpublished = true;
    store::fsio::NO_CLONE.set(true);
    let result = edits.save(Some(&target), &revision, &[]);
    store::fsio::NO_CLONE.set(false);
    assert!(matches!(result, Ok(Saved::Done)), "{result:?}");
    assert!(store::witness::same_bytes(&source, &target, 65 << 20).unwrap());
}

#[test]
fn opening_handle_with_no_change_time_rejects_rewritten_bytes() {
    use store::drill::testing;
    let root = tempfile::tempdir().unwrap();
    let (source, _, edits) = with_stored_note(root.path(), Copy::Absent);
    edits.remember_content(u64::MAX);
    assert!(edits.document.content.get().is_some());
    testing::on(
        "change-time",
        || Err(std::io::ErrorKind::Unsupported.into()),
    );
    let revision = engine::file_revision(&source).unwrap();
    let modified = source.metadata().unwrap().modified().unwrap();
    let mut file = File::options().write(true).open(&source).unwrap();
    std::io::Write::write_all(&mut file, b"OTHER").unwrap();
    file.set_modified(modified).unwrap();
    drop(file);
    let handle = edits.document.opened_bytes().is_err();
    let beside = edits.sha256_beside_save(false)(&revision);
    let opened = edits.opened_sha256(false)(&revision);
    testing::clear();
    assert!(handle && beside.is_none() && opened.is_none());
}

#[test]
fn a_recent_large_local_opening_can_checkpoint_scan_choices() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("large.pdf");
    File::create_new(&source)
        .unwrap()
        .set_len(65 << 20)
        .unwrap();
    let edits = PilotEdit::new(source.clone(), None);
    let revision = engine::file_revision(&source).unwrap();
    store::drill::testing::take_read();
    edits.remember_opening(64 << 20);
    assert_eq!(store::drill::testing::take_read(), 0);
    let expected = crate::preview_cache::hash_file(&source).unwrap();
    assert_eq!(edits.opened_sha256(true)(&revision), Some(expected));
}

#[test]
fn opening_scan_hash_and_content_check_share_one_large_read() {
    use store::drill::testing;
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("large.pdf");
    // Cross two full 4 MiB reads and a partial final block. The opening has no size cap.
    let mut bytes = vec![0; 8 << 20];
    bytes.push(1);
    let length = bytes.len() as u64;
    std::fs::write(&source, &bytes).unwrap();
    let expected = store::witness::hex(&Sha256::digest(&bytes));
    let edits = PilotEdit::new(source.clone(), None);
    let revision = engine::file_revision(&source).unwrap();
    edits.remember_content(u64::MAX);
    testing::take_read();
    let hash = edits.sha256_beside_save(false)(&revision).unwrap();
    assert_eq!(hash, expected);
    assert_eq!(testing::take_read(), length);
    assert_eq!(edits.opened_sha256(false)(&revision), Some(hash));
    assert_eq!(testing::take_read(), length);
}

#[test]
fn a_draft_cancelled_on_admission_never_installs_the_copy() {
    let root = tempfile::tempdir().unwrap();
    let (_, _, edits) = with_stored_note(root.path(), Copy::Absent);
    let permit = Arc::new(());
    let mut progress = CopyProgress {
        permits: Some([Arc::downgrade(&permit), std::sync::Weak::new()]),
        ..Default::default()
    };
    assert!(!edits.keep_copy_with(
        &mut progress,
        |_, _| true,
        |_| panic!("obsolete description")
    ));
    assert!(!copied(&edits));
}

#[test]
fn disk_retry_mid_copy_capacity_loss_keeps_the_note_and_its_pages_after_a_crash() {
    let root = tempfile::tempdir().unwrap();
    let (source, store, edits) = stored_note_with_size(root.path(), Copy::Absent, Some(18 << 20));
    let id = edits.directory_id().unwrap();
    let pages = |i| (i < 3).then(page);
    store::drill::testing::on("manifest-temp-written", || {
        Err(std::io::ErrorKind::StorageFull.into())
    });
    let mut progress = CopyProgress::default();
    let retry = edits.keep_copy_with(&mut progress, |_, needed| needed == 18 << 20, pages);
    store::drill::testing::clear();
    assert!(retry, "retry the failed recovery record");
    assert!(!edits.keep_copy_with(
        &mut progress,
        |_, _| panic!("second transfer"),
        |_| panic!("second page read")
    ));
    assert!(!copied(&edits));
    drop(edits);

    let directory = DocumentDirectory::open(&store, &id).unwrap();
    assert!(directory.snapshot().opened_pages().is_some());
    assert!(directory.snapshot().opened_content().is_some());
    touch(&source);
    let (restored, _) = PilotEdit::recover(source, &store, directory, "tab", pages).unwrap();
    assert!(restored.dirty());
    let plan = restored.history.pending_plan();
    assert_eq!(plan.expected.len(), 1);
    assert_eq!(
        plan.expected[0].fields.get("contents"),
        Some(&json!("Mine"))
    );
    assert!(!restored.changed_since_crash());
}

#[test]
fn disk_retry_recommits_a_description_that_landed_without_a_directory_flush() {
    use store::drill::testing;
    let root = tempfile::tempdir().unwrap();
    let (_, _, edits) = with_stored_note(root.path(), Copy::Absent);
    let mut progress = CopyProgress {
        description_only: true,
        ..Default::default()
    };
    testing::on("atomic-directory-sync", || {
        Err(std::io::ErrorKind::StorageFull.into())
    });
    let run = |progress: &mut CopyProgress| {
        edits.keep_copy_with(
            progress,
            |_, _| panic!("no transfer"),
            |i| (i < 2).then(page),
        )
    };
    assert!(run(&mut progress));
    assert!(
        edits
            .document
            .directory
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .snapshot()
            .opened_pages()
            .is_some()
    );
    testing::take_read();
    assert!(
        run(&mut progress),
        "a landed description still needs a sync"
    );
    testing::clear();
    assert!(!run(&mut progress));
    assert_eq!(testing::take_read(), 0);
}

#[test]
fn disk_retry_can_finish_a_page_record_without_reading_the_pdf_again() {
    use store::drill::testing;
    let root = tempfile::tempdir().unwrap();
    let (_, _, edits) = with_stored_note(root.path(), Copy::Absent);
    testing::on("manifest-temp-written", || {
        Err(std::io::ErrorKind::StorageFull.into())
    });
    let mut progress = CopyProgress::default();
    assert!(edits.keep_copy_with(&mut progress, |_, _| false, |i| (i < 2).then(page)));
    testing::clear();
    testing::take_read();
    edits.keep_copy_with(
        &mut progress,
        |_, _| false,
        |_| panic!("already read the pages"),
    );
    assert_eq!(testing::take_read(), 0);
    let guard = edits.document.directory.lock().unwrap();
    assert!(guard.as_ref().unwrap().snapshot().opened_pages().is_some());
}

/// A file replaced before the first edit: the edits and the copy are of the opened bytes, which only
/// the open handle still has, and the file stays the destination that Save must not overwrite.
#[test]
fn a_first_edit_after_a_replacement_keeps_the_opened_bytes() {
    let root = crate::store::testing::scratch("replaced-before-edit");
    let source = root.join("open.pdf");
    std::fs::write(&source, b"%PDF-1.7\nopened\n").unwrap();
    let store = Store::open(&root.join("store")).unwrap();
    let edits = PilotEdit::new(source.clone(), Some(store));
    let revision = engine::file_revision(&source).unwrap();
    let next = root.join("next.pdf");
    std::fs::write(&next, b"%PDF-1.7\nanother\n").unwrap();
    std::fs::rename(&next, &source).unwrap();
    let mut slot = edits.document.directory.lock().unwrap();
    let directory = ensure_directory(&mut slot, &edits.document, &source, &revision).unwrap();
    let base = edits.document.base(directory, None).unwrap();
    assert_eq!(std::fs::read(&base.path).unwrap(), b"%PDF-1.7\nopened\n");
    assert!(directory.snapshot().destination.is_some());
    assert!(!directory.snapshot().needs_publication());
    assert!(edits.document.destination(directory).unwrap().is_none());
    // The other program puts the opened version back.
    std::fs::write(&source, b"%PDF-1.7\nopened\n").unwrap();
    assert!(edits.document.destination(directory).unwrap().is_some());
    drop((base, slot));
    std::fs::remove_dir_all(root).unwrap();
}

/// After a crash the edits are shown on the pages they were made on. A file only touched meanwhile is
/// still the same file, and one another program changed is not replaced by Save.
#[test]
fn a_crash_recovers_the_edits_with_their_own_pages() {
    let root = crate::store::testing::scratch("crash-with-copy");
    for touched in [true, false] {
        let dir = root.join(touched.to_string());
        std::fs::create_dir(&dir).unwrap();
        let (source, store, edits) = with_stored_note(&dir, Copy::Background);
        let id = edits.directory_id().unwrap();
        drop(edits);
        let opened = std::fs::read(&source).unwrap();
        if !touched {
            std::fs::write(&source, b"%PDF-1.7\nother pages\n").unwrap();
        }
        touch(&source);
        // What a copy cut short by the crash leaves.
        std::fs::write(
            dir.join("store/documents").join(&id).join("r1.pdf.0.tmp"),
            b"half",
        )
        .unwrap();
        let directory = DocumentDirectory::open(&store, &id).unwrap();
        assert!(!directory.path("r1.pdf.0.tmp").exists());
        let page = |_| {
            Some(PageBox {
                view_box: [0., 0., 612., 792.],
                rotation: 0,
                user_unit: 1.,
            })
        };
        let (edits, _) =
            PilotEdit::recover(source.clone(), &store, directory, "tab", page).unwrap();
        assert!(edits.dirty());
        assert_eq!(edits.on_earlier_version(), !touched);
        match edits.working() {
            Some(lease) => {
                assert!(!touched);
                assert_eq!(std::fs::read(&lease.path).unwrap(), opened);
            }
            None => assert!(touched),
        }
        let mut slot = edits.document.directory.lock().unwrap();
        let directory = slot.as_mut().unwrap();
        assert_eq!(
            edits.document.destination(directory).unwrap().is_some(),
            touched
        );
        let base = edits.document.base(directory, None).unwrap();
        assert_eq!(std::fs::read(&base.path).unwrap(), opened);
    }
    std::fs::remove_dir_all(root).unwrap();
}

/// Without a private copy a crash leaves the opened file's content and pages described. A touched file is
/// still the opened one. In other bytes without page marks not even a page with a size of its own is known:
/// the edits are kept until the opened version is back.
#[test]
fn a_start_without_a_copy_judges_the_file_by_its_content_and_pages() {
    let root = crate::store::testing::scratch("no-copy");
    // The note is on the second page, which has a size of its own or that of the others.
    let page = |own: bool, height: f64, count: u32| {
        move |index: u32| {
            (index < count).then_some(PageBox {
                view_box: [0., 0., if own && index != 1 { 500. } else { 612. }, height],
                rotation: 0,
                user_unit: 1.,
            })
        }
    };
    for (index, (touched, own, height, count)) in [
        (true, true, 792., 3),
        (false, true, 792., 3),
        (true, false, 792., 3),
        (false, false, 792., 3),
        (false, true, 842., 3),
        (false, true, 792., 4),
        (false, true, 792., 2),
    ]
    .into_iter()
    .enumerate()
    {
        let case = format!("touched {touched}, own size {own}, {count} pages of {height}");
        let dir = root.join(index.to_string());
        std::fs::create_dir(&dir).unwrap();
        let (source, store, edits) = with_stored_note(&dir, Copy::Absent);
        crate::store::fsio::NO_CLONE.set(true);
        edits.keep_copy_with(&mut Default::default(), |_, _| false, page(own, 792., 3));
        crate::store::fsio::NO_CLONE.set(false);
        assert!(!copied(&edits), "{case}");
        let id = edits.directory_id().unwrap();
        drop(edits);
        let opened = std::fs::read(&source).unwrap();
        if !touched {
            std::fs::write(&source, b"%PDF-1.7\nother pages\n").unwrap();
        }
        touch(&source);
        let recover = |height, count| {
            let directory = DocumentDirectory::open(&store, &id).unwrap();
            PilotEdit::recover(
                source.clone(),
                &store,
                directory,
                "tab",
                page(own, height, count),
            )
            .map(|(edits, _)| edits)
        };
        match recover(height, count) {
            Ok(edits) => {
                assert!(touched && edits.dirty(), "{case}");
                assert!(!edits.changed_since_crash(), "{case}");
            }
            Err(error) => {
                assert_eq!((error, touched), (Unrecovered::OtherPages, false), "{case}");
                std::fs::write(&source, &opened).unwrap();
                let edits = recover(792., 3).unwrap();
                assert!(edits.dirty() && !edits.changed_since_crash(), "{case}");
            }
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn only_a_mark_of_one_page_at_its_place_proves_that_page() {
    for (opened, now, known) in [
        ("a b c", "a b c", vec![0, 1, 2]),
        ("a b c", "a c b", vec![0]),
        ("a b c", "c a b", vec![]),
        // Changed pages, and a file written anew.
        ("a b c", "a x c", vec![0, 2]),
        ("a b c", "x y z", vec![]),
        // Pages that look alike can have changed places, and some have no mark at all.
        ("a b b", "a b b", vec![0]),
        ("a b c", "a b b", vec![0]),
        ("a b b", "a b c", vec![0]),
        ("- a -", "- a x", vec![1]),
    ] {
        let found: Vec<_> = pages_in_place(opened, now).into_iter().collect();
        assert_eq!(found, known, "{opened} -> {now}");
    }
}

/// A draft of an earlier read has only edits that wait for the bytes. On a file whose pages nobody knows they
/// stay stored like any other, and come back with the opened file.
#[test]
fn edits_that_wait_for_the_bytes_do_not_show_on_unknown_pages() {
    let root = tempfile::tempdir().unwrap();
    let (source, store, edits) = with_stored_note(root.path(), Copy::Absent);
    let id = edits.directory_id().unwrap();
    drop(edits);
    let stored = || {
        let directory = DocumentDirectory::open(&store, &id).unwrap();
        let name = directory.snapshot().drafts.clone().unwrap();
        std::fs::read(directory.path(&name)).unwrap()
    };
    let mut record: Value = serde_json::from_slice(&stored()).unwrap();
    record["annotationRecovery"]["payload"]["annotationReadRevision"] = json!("0");
    let record = serde_json::to_vec(&record).unwrap();
    {
        let directory = DocumentDirectory::open(&store, &id).unwrap();
        let name = directory.snapshot().drafts.clone().unwrap();
        std::fs::write(directory.path(&name), &record).unwrap();
    }
    let recover = || {
        let directory = DocumentDirectory::open(&store, &id).unwrap();
        PilotEdit::recover(source.clone(), &store, directory, "tab", |index| {
            (index < 3).then(page)
        })
        .map(|(edits, _)| (edits.late.len(), edits.dirty()))
    };
    let opened = std::fs::read(&source).unwrap();
    let modified = std::fs::metadata(&source).unwrap().modified().unwrap();
    std::fs::write(&source, [&opened[..], b"more"].concat()).unwrap();
    // The second start must not know more than the first one.
    for _ in 0..2 {
        assert_eq!(recover(), Err(Unrecovered::OtherPages));
        assert_eq!(stored(), record);
    }
    std::fs::write(&source, &opened).unwrap();
    let file = File::options().write(true).open(&source).unwrap();
    file.set_modified(modified).unwrap();
    drop(file);
    assert_eq!(recover(), Ok((1, true)));
}

/// Nothing was recorded about the opened content. A file of another size or time does not take the edits:
/// they stay stored, and come back when a file of the opened size and time is there.
#[test]
fn edits_without_a_record_of_their_file_wait_for_its_size_and_time() {
    let page = |index: u32| (index < 3).then(page);
    for longer in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let (source, store, edits) = with_stored_note(root.path(), Copy::Absent);
        let id = edits.directory_id().unwrap();
        drop(edits);
        let opened = std::fs::read(&source).unwrap();
        let modified = std::fs::metadata(&source).unwrap().modified().unwrap();
        let put = |bytes: &[u8], at| {
            std::fs::write(&source, bytes).unwrap();
            let file = File::options().write(true).open(&source).unwrap();
            file.set_modified(at).unwrap();
        };
        let recover = || {
            let directory = DocumentDirectory::open(&store, &id).unwrap();
            PilotEdit::recover(source.clone(), &store, directory, "tab", page)
                .map(|(edits, _)| (edits.dirty(), edits.changed_since_crash()))
        };
        if longer {
            put(&[&opened[..], b"more"].concat(), modified);
        } else {
            put(&opened, modified + std::time::Duration::from_secs(60));
        }
        for _ in 0..2 {
            assert_eq!(recover(), Err(Unrecovered::OtherPages), "longer: {longer}");
        }
        put(&opened, modified);
        assert_eq!(
            recover().map(|(dirty, _)| dirty),
            Ok(true),
            "longer: {longer}"
        );
    }
}

/// The document of `with_stored_note` with a page check, and what its store knows of the opened bytes.
fn with_known_bytes(root: &Path, copy: Copy) -> (PathBuf, Store, String) {
    let (source, store, edits) = with_stored_note(root, copy);
    if copy == Copy::Absent {
        crate::store::fsio::NO_CLONE.set(true);
        edits.keep_copy_with(
            &mut Default::default(),
            |_, _| false,
            |index| (index < 3).then(page),
        );
        crate::store::fsio::NO_CLONE.set(false);
    }
    let id = edits.directory_id().unwrap();
    (source, store, id)
}

/// The first window waits for a start after a crash. A file the system has not seen change is not read,
/// any other one once.
#[test]
fn a_start_after_a_crash_reads_an_unchanged_file_not_at_all_and_another_once() {
    use crate::store::drill::testing as drill;
    for copy in [Copy::Background, Copy::Absent] {
        for saved in [false, true] {
            let root = tempfile::tempdir().unwrap();
            drill::let_time_pass();
            let (source, store, id) = with_known_bytes(root.path(), copy);
            if saved {
                let mut directory = DocumentDirectory::open(&store, &id).unwrap();
                let saved = directory
                    .save(SaveOptions {
                        expected: directory.state().current.map(|current| current.id),
                        commit: Some(Mutation::new(Change::Append(b"an edit\n"))),
                        ..SaveOptions::default()
                    })
                    .unwrap();
                assert!(matches!(saved, SaveResult::Saved { .. }), "{copy:?}");
            }
            let length = std::fs::metadata(&source).unwrap().len();
            let recover = |case: &str, read: u64, same: bool| {
                let case = format!("{copy:?}, saved {saved}, {case}");
                drill::take_read();
                let directory = DocumentDirectory::open(&store, &id).unwrap();
                let (edits, _) =
                    PilotEdit::recover(source.clone(), &store, directory, "tab", |index| {
                        (index < 3).then(page)
                    })
                    .unwrap();
                assert_eq!(drill::take_read(), read, "{case}");
                assert!(!edits.changed_since_crash(), "{case}");
                assert_eq!(edits.on_earlier_version(), !same, "{case}");
            };
            recover("unchanged", 0, true);
            recover("unchanged, again", 0, true);
            touch(&source);
            recover("touched", length, true);
            recover("touched, again", 0, true);
            if copy == Copy::Background || saved {
                let mut bytes = std::fs::read(&source).unwrap();
                bytes[10] ^= 1;
                std::fs::write(&source, &bytes).unwrap();
                touch(&source);
                recover("other bytes", length, false);
                std::fs::write(&source, b"%PDF-1.7\n").unwrap();
                recover("another length", 0, false);
            }
            drill::clear();
        }
    }
}

/// A start after a crash can show a document over a change that no number tells. No command goes on from
/// those bytes, and a Save does not lose them.
#[test]
fn a_save_after_a_crash_still_compares_the_bytes() {
    use crate::store::drill::testing as drill;
    for (copy, named) in [
        (Copy::Background, false),
        (Copy::Absent, false),
        (Copy::Absent, true),
    ] {
        let case = format!("{copy:?}, named by the baseline: {named}");
        let root = tempfile::tempdir().unwrap();
        drill::stop_clock();
        let (source, store, id) = with_known_bytes(root.path(), copy);
        if named {
            let witness = store::witness::file_witness(&source, true).unwrap();
            let look = store::witness::Seen::at_path(&source, false)
                .unwrap()
                .unwrap();
            DocumentDirectory::open(&store, &id)
                .unwrap()
                .rebaseline_seen(witness.unwrap(), look.lasting())
                .unwrap();
        }
        let fact = store::witness::path_fact(&source).unwrap();
        let modified = std::fs::metadata(&source).unwrap().modified().unwrap();
        let mut other = std::fs::read(&source).unwrap();
        other[10] ^= 1;
        let mut file = File::options().write(true).open(&source).unwrap();
        std::io::Write::write_all(&mut file, &other).unwrap();
        file.set_modified(modified).unwrap();
        drop(file);
        assert_eq!(store::witness::path_fact(&source).unwrap(), fact, "{case}");

        drill::take_read();
        let directory = DocumentDirectory::open(&store, &id).unwrap();
        let (edits, _) = PilotEdit::recover(source.clone(), &store, directory, "tab", |index| {
            (index < 3).then(page)
        })
        .unwrap();
        assert_eq!(drill::take_read(), 0, "{case}");
        // The earlier frozen change time can no longer prove the destination.
        drill::clear();
        let mut slot = edits.document.directory.lock().unwrap();
        let directory = slot.as_mut().unwrap();
        // What a page command and Undo ask before they take the file for the document's own.
        let found = edits.document.destination_by_content(directory).unwrap();
        assert_eq!(found, None, "{case}");
        let saved = directory
            .save(SaveOptions {
                expected: directory.state().current.map(|current| current.id),
                commit: Some(Mutation::new(Change::Append(b"an edit\n"))),
                ..SaveOptions::default()
            })
            .unwrap();
        drill::clear();
        assert!(
            matches!(saved, SaveResult::Conflict { .. }),
            "{case}: {saved:?}"
        );
        assert_eq!(std::fs::read(source).unwrap(), other, "{case}");
    }
}

/// While the app was away a file with the same size and time took the place of the opened one. Only what the
/// store knew before the crash can tell whether its bytes are the opened ones; what the next start reads
/// proves nothing. Without that proof the old witness stays and Save does not replace the file.
#[test]
fn a_file_of_the_same_size_and_time_after_a_crash_needs_proof_from_before() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Known {
        Nothing,
        /// Nothing, in a record of a version that did not describe the opened file.
        Older,
        /// Read since the opening, but the crash came before the pages were described.
        Read,
        Content,
        /// The baseline itself names it, as the predecessor's can.
        Baseline,
        Copy,
    }
    let save_is_refused = |directory: &mut DocumentDirectory, case: &str| {
        let saved = directory
            .save(SaveOptions {
                expected: directory.state().current.map(|current| current.id),
                commit: Some(Mutation::new(Change::Append(b"an edit\n"))),
                ..SaveOptions::default()
            })
            .unwrap();
        assert!(matches!(saved, SaveResult::Conflict { .. }), "{case}");
    };
    let page = |index: u32| {
        (index < 3).then_some(PageBox {
            view_box: [0., 0., if index == 1 { 612. } else { 500. }, 792.],
            rotation: 0,
            user_unit: 1.,
        })
    };
    for (known, same, in_place) in [
        (Known::Nothing, true, false),
        (Known::Nothing, false, false),
        (Known::Older, true, false),
        (Known::Older, false, false),
        (Known::Read, true, false),
        (Known::Read, false, false),
        (Known::Content, true, false),
        (Known::Content, false, false),
        (Known::Baseline, true, false),
        (Known::Baseline, false, false),
        // Not even another file: its bytes written over, and the time put back.
        (Known::Baseline, false, true),
        (Known::Content, false, true),
        (Known::Copy, false, true),
        (Known::Copy, true, false),
        (Known::Copy, false, false),
    ] {
        let case = format!("known: {known:?}, same bytes: {same}, in place: {in_place}");
        let root = tempfile::tempdir().unwrap();
        let copy = if known == Known::Copy {
            Copy::Background
        } else {
            Copy::Absent
        };
        let (source, store, edits) = with_stored_note(root.path(), copy);
        if known == Known::Content {
            crate::store::fsio::NO_CLONE.set(true);
            edits.keep_copy_with(&mut Default::default(), |_, _| false, page);
            crate::store::fsio::NO_CLONE.set(false);
        }
        if known == Known::Baseline {
            let named = store::witness::file_witness(&source, true)
                .unwrap()
                .unwrap();
            let mut slot = edits.document.directory.lock().unwrap();
            slot.as_mut().unwrap().rebaseline(named).unwrap();
        }
        if known == Known::Read {
            edits.remember_content(u64::MAX);
            let mut slot = edits.document.directory.lock().unwrap();
            edits.document.describe_known(slot.as_mut().unwrap());
        }
        let id = edits.directory_id().unwrap();
        drop(edits);
        if known == Known::Older {
            as_an_older_version(&store, &id);
        }

        let mut bytes = std::fs::read(&source).unwrap();
        if !same {
            bytes[10] ^= 1;
        }
        let modified = std::fs::metadata(&source).unwrap().modified().unwrap();
        let other = if in_place {
            source.clone()
        } else {
            root.path().join("other.pdf")
        };
        std::fs::write(&other, &bytes).unwrap();
        let file = File::options().write(true).open(&other).unwrap();
        file.set_modified(modified).unwrap();
        drop(file);
        if !in_place {
            std::fs::rename(&other, &source).unwrap();
        }
        let fact = store::witness::path_fact(&source).unwrap();

        // The second start must not know more than the first one.
        for start in 1..=2 {
            let case = format!("{case}, start {start}");
            let directory = DocumentDirectory::open(&store, &id).unwrap();
            let recovered = PilotEdit::recover(source.clone(), &store, directory, "tab", page);
            let is_kept = match known {
                Known::Nothing => true,
                Known::Older | Known::Copy => false,
                Known::Read | Known::Content | Known::Baseline => !same,
            };
            if is_kept {
                // Other bytes or unknown ones, and nothing tells the pages: the edits stay stored.
                assert_eq!(recovered.map(drop), Err(Unrecovered::OtherPages), "{case}");
                let mut directory = DocumentDirectory::open(&store, &id).unwrap();
                assert!(directory.snapshot().drafts.is_some(), "{case}");
                save_is_refused(&mut directory, &case);
                assert_eq!(std::fs::read(&source).unwrap(), bytes, "{case}");
                continue;
            }
            let (edits, _) = recovered.unwrap();
            assert!(edits.dirty(), "{case}");
            // As the session does once the document is open and edited.
            edits.remember_content(u64::MAX);
            edits.keep_copy_with(&mut Default::default(), |_, _| true, page);
            let proven = same && known != Known::Older;
            assert_eq!(
                edits.changed_since_crash(),
                !proven && known != Known::Copy,
                "{case}"
            );
            let mut slot = edits.document.directory.lock().unwrap();
            let directory = slot.as_mut().unwrap();
            assert_eq!(
                edits.document.working_lease(directory).is_some(),
                known == Known::Copy && !same,
                "the pages on screen: {case}"
            );
            let _ = edits.document.destination(directory);
            let _ = edits.document.destination_by_content(directory);
            let baseline = directory.snapshot().baseline.clone().unwrap();
            let file = fact.as_deref().unwrap();
            assert_eq!(baseline.starts_with(file), proven || in_place, "{case}");
            assert_eq!(
                store::witness::content_fact(&baseline).is_some(),
                known == Known::Baseline,
                "{case}"
            );
            if proven || start == 1 {
                continue;
            }
            let saved = directory
                .save(SaveOptions {
                    expected: directory.state().current.map(|current| current.id),
                    commit: Some(Mutation::new(Change::Append(b"an edit\n"))),
                    ..SaveOptions::default()
                })
                .unwrap();
            assert!(matches!(saved, SaveResult::Conflict { .. }), "{case}");
            assert_eq!(std::fs::read(&source).unwrap(), bytes, "{case}");
        }
    }
}

/// Draws one more note on `page_index` while a Save holds the document's directory, and writes it as that
/// Save does. Nothing after that runs, as after a kill.
pub(super) fn draw_during_a_save(edits: &PilotEdit, page_index: u32, page: PageBox) {
    let during = DuringSave::new(edits.clone());
    {
        let mut slot = edits.document.directory.lock().unwrap();
        let directory = slot.as_mut().unwrap();
        let (files, _) = directory.begin_meanwhile();
        during.begin(files, directory.id(), history_revision(directory));
    }
    let mut drawn = edits.clone();
    let mut note = NoteDraft::sticky(page_index, page, [80., 500.], "#ffd400").unwrap();
    note.text = "Drawn during the Save".into();
    drawn.accept_sticky(note).unwrap();
    assert!(during.update(drawn, Default::default()).1);
    assert_eq!(during.write(), Some(true));
}

/// Reading the pages can fail after the directory has opened. A later start needs both drafts intact.
#[test]
fn a_save_draft_waits_for_its_pages_before_replacing_the_previous_draft() {
    let root = tempfile::tempdir().unwrap();
    let (source, store, edits) = with_stored_note(root.path(), Copy::Absent);
    let page = PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    draw_during_a_save(&edits, 1, page);
    let id = edits.directory_id().unwrap();
    let (earlier, side) = {
        let slot = edits.document.directory.lock().unwrap();
        let directory = slot.as_ref().unwrap();
        (
            directory.path(directory.snapshot().drafts.as_ref().unwrap()),
            directory.path("drafts-meanwhile-1.json"),
        )
    };
    drop(edits);
    let bytes = |path: &Path| std::fs::read(path).unwrap();
    let before = [bytes(&earlier), bytes(&side)];
    let open = || DocumentDirectory::open(&store, &id).unwrap();
    assert!(PilotEdit::recover(source.clone(), &store, open(), "tab", |_| None).is_err());
    assert_eq!([bytes(&earlier), bytes(&side)], before);
    for _ in 0..2 {
        let (edits, _) =
            PilotEdit::recover(source.clone(), &store, open(), "tab", |_| Some(page)).unwrap();
        assert_eq!(edits.pending().count(), 2);
        assert!(!earlier.exists() && !side.exists());
    }
}

/// The note damaged in the combined file still has its earlier text in the standalone draft.
struct PartialSave {
    source: PathBuf,
    store: Store,
    page: PageBox,
    id: String,
    earlier: PathBuf,
    side: PathBuf,
}

impl PartialSave {
    fn new(root: &Path) -> Self {
        let (source, store, edits) = with_stored_note(root, Copy::Absent);
        let page = PageBox {
            view_box: [0., 0., 612., 792.],
            rotation: 0,
            user_unit: 1.,
        };
        draw_during_a_save(&edits, 1, page);
        let id = edits.directory_id().unwrap();
        let (dir, earlier) = {
            let slot = edits.document.directory.lock().unwrap();
            let directory = slot.as_ref().unwrap();
            (
                directory.path(""),
                directory.snapshot().drafts.clone().unwrap(),
            )
        };
        drop(edits);
        let side = "drafts-meanwhile-1.json";
        let mut record: Value =
            serde_json::from_slice(&std::fs::read(dir.join(side)).unwrap()).unwrap();
        let notes = record["1"]["annotationRecovery"]["payload"]["entities"]
            .as_array_mut()
            .unwrap();
        let note = notes
            .iter_mut()
            .find(|note| note["contents"] == "Mine")
            .unwrap();
        *note = Value::Null;
        let damaged = serde_json::to_vec(&record).unwrap();
        std::fs::write(dir.join(side), &damaged).unwrap();

        Self {
            source,
            store,
            page,
            id,
            earlier: dir.join(earlier),
            side: dir.join(side),
        }
    }

    fn recover(&self) -> Result<PilotEdit, Unrecovered> {
        let directory = DocumentDirectory::open(&self.store, &self.id).unwrap();
        PilotEdit::recover(self.source.clone(), &self.store, directory, "tab", |_| {
            Some(self.page)
        })
        .map(|(edits, _)| edits)
    }

    fn copy(&self, path: &Path) -> PathBuf {
        let name = path.file_name().unwrap().to_str().unwrap();
        self.store
            .root()
            .join("left-out")
            .join(format!("{}.{name}", self.id))
    }
}

#[test]
fn partial_recovery_keeps_both_the_earlier_note_and_the_record_of_the_save() {
    use crate::store::installed::left_out;
    let root = tempfile::tempdir().unwrap();
    let case = PartialSave::new(root.path());
    let intact = std::fs::read(&case.earlier).unwrap();
    let damaged = std::fs::read(&case.side).unwrap();
    let edits = case.recover().unwrap();
    assert!(edits.is_partly_recovered);
    assert_eq!(edits.pending().count(), 1);
    assert_eq!(
        edits.pending().next().unwrap().fields["contents"],
        "Drawn during the Save"
    );
    drop(edits);
    let earlier = case.copy(&case.earlier);
    let side = case.copy(&case.side);
    assert_eq!(std::fs::read(&earlier).unwrap(), intact);
    assert_eq!(std::fs::read(&side).unwrap(), damaged);

    // A second stop leaves a standalone, still incomplete draft. Close all the startup notices.
    assert!(case.recover().unwrap().is_partly_recovered);
    let store = case.store.root();
    let due = || left_out::untold(store).take_copies(store);
    let copies = due();
    assert!(copies.contains(&earlier) && copies.contains(&side));
    for copy in &copies {
        left_out::seen(copy).unwrap();
    }
    assert!(due().is_empty());
    let named = left_out::name_again(store, &case.id).unwrap();
    assert_eq!(
        named.iter().collect::<BTreeSet<_>>(),
        copies.iter().collect()
    );
    assert_eq!(due().len(), copies.len());
    assert!(left_out::name_again(store, &case.id).unwrap().is_empty());
}

#[test]
fn partial_recovery_reuses_the_same_copies_after_a_failed_commit() {
    use crate::store::{drill::testing, installed::left_out};
    let root = tempfile::tempdir().unwrap();
    let case = PartialSave::new(root.path());
    let taken = case.copy(&case.side);
    std::fs::create_dir_all(taken.parent().unwrap()).unwrap();
    std::fs::write(&taken, b"other work").unwrap();
    let store = case.store.root();
    let copies = || {
        left_out::untold(store)
            .take_copies(store)
            .into_iter()
            .collect::<BTreeSet<_>>()
    };
    testing::on("commit", || Err(std::io::ErrorKind::StorageFull.into()));
    let failed = case.recover();
    testing::clear();
    assert!(failed.is_err());
    assert!(case.earlier.exists() && case.side.exists());
    let before = copies();
    assert_eq!(before.len(), 3);
    case.recover().unwrap();
    assert_eq!(std::fs::read(taken).unwrap(), b"other work");
    assert_eq!(copies(), before);
}

#[test]
fn partial_recovery_reports_a_missing_earlier_draft_and_shows_the_readable_note() {
    use crate::store::installed::left_out;
    let root = tempfile::tempdir().unwrap();
    let case = PartialSave::new(root.path());
    let damaged = std::fs::read(&case.side).unwrap();
    std::fs::remove_file(&case.earlier).unwrap();
    let edits = case.recover().unwrap();
    assert_eq!(
        edits.pending().next().unwrap().fields["contents"],
        "Drawn during the Save"
    );
    assert_eq!(std::fs::read(case.copy(&case.side)).unwrap(), damaged);
    let store = case.store.root();
    let strings = crate::shell::catalog::Strings::new(0);
    let mut untold = left_out::untold(store);
    assert_eq!(untold.take_copies(store), [case.copy(&case.side)]);
    let notices = untold.notices(store, &strings);
    assert_eq!(notices.len(), 1);
    assert!(notices[0].contains(&*case.earlier.to_string_lossy()));
    untold.told(store).unwrap();
    assert_eq!(left_out::untold(store).notices(store, &strings).len(), 1);
}

#[test]
fn partial_recovery_refuses_an_existing_earlier_draft_it_cannot_read() {
    let root = tempfile::tempdir().unwrap();
    let case = PartialSave::new(root.path());
    let damaged = std::fs::read(&case.side).unwrap();
    std::fs::remove_file(&case.earlier).unwrap();
    std::fs::create_dir(&case.earlier).unwrap();
    assert!(case.recover().is_err());
    assert!(case.earlier.is_dir());
    assert_eq!(std::fs::read(&case.side).unwrap(), damaged);
}

/// The app dies in a Save, and a file with the same size and time takes the place of the opened one. What was
/// drawn during that Save needs the same proof of its pages as an ordinary draft. A record of a version that
/// did not note this has only the size and time, and stays readable.
#[test]
fn work_drawn_during_a_cut_save_needs_the_same_proof_as_a_draft() {
    let page = |index: u32| {
        (index < 3).then_some(PageBox {
            view_box: [0., 0., 612., 792.],
            rotation: 0,
            user_unit: 1.,
        })
    };
    for is_older in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let (source, store, edits) = with_stored_note(root.path(), Copy::Absent);
        draw_during_a_save(&edits, 1, page(1).unwrap());
        let id = edits.directory_id().unwrap();
        let record = {
            let slot = edits.document.directory.lock().unwrap();
            slot.as_ref().unwrap().path("manifest.json")
        };
        drop(edits);
        if is_older {
            let bytes = std::fs::read(&record).unwrap();
            let mut fields: serde_json::Map<String, Value> =
                serde_json::from_slice(&bytes).unwrap();
            fields.remove("evbNeedsProof").unwrap();
            std::fs::write(&record, serde_json::to_vec(&fields).unwrap()).unwrap();
        }
        let mut bytes = std::fs::read(&source).unwrap();
        bytes[10] ^= 1;
        let modified = std::fs::metadata(&source).unwrap().modified().unwrap();
        let other = root.path().join("other.pdf");
        std::fs::write(&other, &bytes).unwrap();
        let file = File::options().write(true).open(&other).unwrap();
        file.set_modified(modified).unwrap();
        drop(file);
        std::fs::rename(&other, &source).unwrap();

        // The first start takes the work into the record, the second one finds it there.
        for start in 1..=2 {
            let case = format!("older record: {is_older}, start {start}");
            let directory = DocumentDirectory::open(&store, &id).unwrap();
            assert_eq!(directory.snapshot().needs_proof(), !is_older, "{case}");
            let drafts = directory.drafts().unwrap().unwrap().to_string();
            assert!(drafts.contains("Drawn during the Save"), "{case}");
            let recovered = PilotEdit::recover(source.clone(), &store, directory, "tab", page)
                .map(|(edits, _)| edits.pending().count());
            let expected = if is_older {
                Ok(2)
            } else {
                Err(Unrecovered::OtherPages)
            };
            assert_eq!(recovered, expected, "{case}");
        }
    }
}

/// Another program writes over the open file and puts the time back. Once the bytes were compared, its size,
/// time and id must not bring the other pages back on screen.
#[test]
fn a_file_found_to_hold_other_bytes_stays_out_of_view() {
    let root = tempfile::tempdir().unwrap();
    let (source, _store, edits) = with_stored_note(root.path(), Copy::Background);
    let opened = std::fs::read(&source).unwrap();
    let modified = std::fs::metadata(&source).unwrap().modified().unwrap();
    let write = |bytes: &[u8]| {
        std::fs::write(&source, bytes).unwrap();
        let file = File::options().write(true).open(&source).unwrap();
        file.set_modified(modified).unwrap();
    };
    let mut other = opened.clone();
    other[10] ^= 1;
    write(&other);
    let slot = &edits.document;
    let mut directory = slot.directory.lock().unwrap();
    let directory = directory.as_mut().unwrap();
    assert!(slot.destination_by_content(directory).unwrap().is_none());
    for _ in 0..2 {
        assert!(slot.destination(directory).unwrap().is_none());
        let shown = slot.working_lease(directory).expect("the store's copy");
        assert_eq!(std::fs::read(&shown.path).unwrap(), opened);
    }
    // The opened bytes come back: a comparison takes the file again.
    write(&opened);
    assert!(slot.destination_by_content(directory).unwrap().is_some());
    assert!(slot.destination(directory).unwrap().is_some());
    assert!(slot.working_lease(directory).is_none());
}

/// A file that cannot be read after a crash is not taken for the opened one by its size and time: the store's
/// copy stays on screen until a comparison succeeds.
#[cfg(unix)]
#[test]
fn a_file_unreadable_after_a_crash_stays_out_of_view_until_it_is_compared() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let (source, store, edits) = with_stored_note(root.path(), Copy::Background);
    let opened = std::fs::read(&source).unwrap();
    let id = edits.directory_id().unwrap();
    drop(edits);
    let mode = |mode| {
        std::fs::set_permissions(&source, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    mode(0o000);
    if File::open(&source).is_ok() {
        // The superuser reads it all the same.
        return;
    }
    let directory = DocumentDirectory::open(&store, &id).unwrap();
    let page = |index: u32| {
        (index < 3).then_some(PageBox {
            view_box: [0., 0., 612., 792.],
            rotation: 0,
            user_unit: 1.,
        })
    };
    let (edits, _) = PilotEdit::recover(source.clone(), &store, directory, "tab", page).unwrap();
    let slot = &edits.document;
    let mut directory = slot.directory.lock().unwrap();
    let directory = directory.as_mut().unwrap();
    // Neither a failed comparison nor a look at the size and time changes that.
    assert!(slot.destination_by_content(directory).unwrap().is_none());
    mode(0o600);
    for _ in 0..2 {
        assert!(slot.destination(directory).unwrap().is_none());
        let shown = slot.working_lease(directory).expect("the store's copy");
        assert_eq!(std::fs::read(&shown.path).unwrap(), opened);
    }
    assert!(slot.destination_by_content(directory).unwrap().is_some());
    assert!(slot.destination(directory).unwrap().is_some());
    assert!(slot.working_lease(directory).is_none());
}

/// The file is away for a moment when the app starts after a crash. Nobody compared the one that is there
/// later, so the edits stay stored until a start finds the opened file.
#[test]
fn edits_whose_file_is_away_at_the_start_wait_for_it() {
    for known in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let (source, store, id) = if known {
            with_known_bytes(root.path(), Copy::Absent)
        } else {
            let (source, store, edits) = with_stored_note(root.path(), Copy::Absent);
            (source, store, edits.directory_id().unwrap())
        };
        let recover = || {
            let directory = DocumentDirectory::open(&store, &id).unwrap();
            assert!(directory.snapshot().drafts.is_some());
            PilotEdit::recover(source.clone(), &store, directory, "tab", |index| {
                (index < 3).then(page)
            })
            .map(|(edits, _)| (edits.dirty(), edits.changed_since_crash()))
        };
        let away = root.path().join("away.pdf");
        std::fs::rename(&source, &away).unwrap();
        for _ in 0..2 {
            let found = recover();
            assert!(matches!(found, Err(Unrecovered::Failed(_))), "{found:?}");
        }
        std::fs::rename(&away, &source).unwrap();
        assert_eq!(recover(), Ok((true, false)), "known: {known}");
    }
}

/// The pages are read from the path after the content was. A sync program that puts another file of the same
/// size and time there, before or during that read, must not lend its pages to the opened content.
#[test]
fn pages_of_another_file_never_describe_the_opened_one() {
    for swapped_before in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let (source, store, edits) = with_stored_note(root.path(), Copy::Absent);
        edits.remember_content(u64::MAX);
        let [other, away] = ["other.pdf", "away.pdf"].map(|name| root.path().join(name));
        let mut bytes = std::fs::read(&source).unwrap();
        bytes[10] ^= 1;
        std::fs::write(&other, bytes).unwrap();
        let file = File::options().write(true).open(&other).unwrap();
        file.set_modified(std::fs::metadata(&source).unwrap().modified().unwrap())
            .unwrap();
        drop(file);
        let swap = |from: &Path| {
            std::fs::rename(&source, &away).unwrap();
            std::fs::rename(from, &source).unwrap();
        };
        if swapped_before {
            swap(&other);
            std::fs::rename(&away, &other).unwrap();
        }
        // The file at the path changes while its pages are read: to the other one, or back to the opened one.
        let is_swapped = std::cell::Cell::new(false);
        crate::store::fsio::NO_CLONE.set(true);
        edits.keep_copy_with(
            &mut Default::default(),
            |_, _| false,
            |index| {
                if !is_swapped.replace(true) {
                    swap(&other);
                }
                (index < 3).then(page)
            },
        );
        crate::store::fsio::NO_CLONE.set(false);
        let id = edits.directory_id().unwrap();
        drop(edits);
        let directory = DocumentDirectory::open(&store, &id).unwrap();
        let record = directory.snapshot();
        assert!(record.current.is_none() && record.opened_content().is_some());
        assert_eq!(
            (record.opened_pages(), record.opened_marks()),
            (None, None),
            "swapped before: {swapped_before}"
        );
    }
}

/// Where the opened bytes are known, the same size and time under another device and file id do not pass for
/// the opened file: the bytes decide.
#[test]
fn a_renumbered_file_is_the_opened_one_only_with_its_known_bytes() {
    use crate::store::{manifest, witness};
    let root = crate::store::testing::scratch("renumbered");
    let page = |index: u32| {
        (index < 3).then_some(PageBox {
            // A size of its own does not make a page of changed bytes known.
            view_box: [0., 0., 612., 792. + f64::from(index)],
            rotation: 0,
            user_unit: 1.,
        })
    };
    for (index, (copy, same)) in [
        (Copy::Absent, true),
        (Copy::Absent, false),
        (Copy::Background, true),
        (Copy::Background, false),
    ]
    .into_iter()
    .enumerate()
    {
        let case = format!("{copy:?}, same bytes {same}");
        let dir = root.join(index.to_string());
        std::fs::create_dir(&dir).unwrap();
        let (source, store, edits) = with_stored_note(&dir, copy);
        if copy == Copy::Absent {
            crate::store::fsio::NO_CLONE.set(true);
            edits.keep_copy_with(&mut Default::default(), |_, _| false, page);
            crate::store::fsio::NO_CLONE.set(false);
        }
        let id = edits.directory_id().unwrap();
        drop(edits);
        if !same {
            let modified = source.metadata().unwrap().modified().unwrap();
            let mut bytes = std::fs::read(&source).unwrap();
            *bytes.last_mut().unwrap() = b'!';
            std::fs::write(&source, bytes).unwrap();
            let file = File::options().write(true).open(&source).unwrap();
            file.set_modified(modified).unwrap();
        }
        let fact = witness::path_fact(&source).unwrap().unwrap();
        // The store wrote the fact the file had on the other disk, in every place.
        let elsewhere = {
            let parts: Vec<_> = fact.split(':').collect();
            [parts[0], parts[1], parts[2], "1", "2"].join(":")
        };
        let path = dir.join("store/documents").join(&id).join("manifest.json");
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains(&fact), "{case}");
        std::fs::write(&path, written.replace(&fact, &elsewhere)).unwrap();

        let directory = DocumentDirectory::open(&store, &id).unwrap();
        let recovered = PilotEdit::recover(source.clone(), &store, directory, "tab", page);
        let found = manifest::decode_bytes(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(found.baseline == Some(fact), same, "{case}");
        if copy == Copy::Absent && !same {
            assert_eq!(recovered.map(drop), Err(Unrecovered::OtherPages), "{case}");
            continue;
        }
        let (edits, _) = recovered.unwrap();
        assert!(edits.dirty(), "{case}");
        if copy == Copy::Absent {
            assert!(!edits.changed_since_crash(), "{case}");
        } else {
            let mut slot = edits.document.directory.lock().unwrap();
            let directory = slot.as_mut().unwrap();
            assert_eq!(
                edits.document.destination(directory).unwrap().is_some(),
                same,
                "{case}"
            );
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

/// Another program replaces, rewrites or only touches the open PDF. Save never overwrites other bytes.
/// Save As, Save, a page command and OCR apply to the pages that were opened, or say why they cannot. For
/// a file with the same bytes nothing has changed.
#[test]
#[ignore = "requires evb-engine beside the test executable"]
fn edits_never_join_the_pages_of_a_file_another_program_put_there() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Command {
        SaveAs,
        CleanSaveAs,
        SaveThenSaveAs,
        PageThenSaveAs,
        Ocr,
    }
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Other {
        /// Renamed over the open file; `Rewritten` writes into it.
        Replaced,
        Rewritten,
        Touched,
        SameBytes,
    }
    let root = crate::store::testing::scratch("replaced-source");
    let mut cases = Vec::new();
    for command in [
        Command::SaveAs,
        Command::CleanSaveAs,
        Command::SaveThenSaveAs,
        Command::PageThenSaveAs,
        Command::Ocr,
    ] {
        for other in [
            Other::Replaced,
            Other::Rewritten,
            Other::Touched,
            Other::SameBytes,
        ] {
            cases.extend([true, false].map(|checkpointed| (command, other, checkpointed)));
        }
    }
    for (index, (command, other, checkpointed)) in cases.into_iter().enumerate() {
        let case = format!("{command:?}, {other:?}, checkpointed {checkpointed}");
        let dir = root.join(index.to_string());
        std::fs::create_dir(&dir).unwrap();
        let source = dir.join("open.pdf");
        std::fs::copy("tests/fixtures/print/marked-two-page.pdf", &source).unwrap();
        let revision = engine::file_revision(&source).unwrap();
        let boxes = recovery::pages(&source);
        let pages = [boxes(0).unwrap(), boxes(1).unwrap()];
        let store = Store::open(&dir.join("store")).unwrap();
        let mut edits = PilotEdit::new(source.clone(), Some(store));
        edits
            .import(PilotEdit::read_annotations(&source).unwrap(), &revision)
            .unwrap();
        edits.remember_content(u64::MAX);
        let mut note = NoteDraft::sticky(1, pages[1], [80., 700.], "#ffd400").unwrap();
        note.text = "Mine".into();
        edits.accept_sticky(note).unwrap();
        if checkpointed {
            let permit = Arc::new(());
            edits
                .clone()
                .store_drafts(&revision, &Default::default(), &Arc::downgrade(&permit))
                .unwrap();
        }
        if command == Command::CleanSaveAs {
            assert!(edits.undo());
        }
        let opened = std::fs::read(&source).unwrap();
        let bytes = match other {
            Other::Replaced | Other::Rewritten => other_program_pdf(),
            Other::Touched | Other::SameBytes => opened,
        };
        match other {
            Other::Rewritten => std::fs::write(&source, &bytes).unwrap(),
            Other::Touched => {
                let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
                let file = File::options().write(true).open(&source).unwrap();
                file.set_modified(later).unwrap();
            }
            Other::Replaced | Other::SameBytes => {
                let replacement = dir.join("replacement.pdf");
                std::fs::write(&replacement, &bytes).unwrap();
                std::fs::rename(&replacement, &source).unwrap();
            }
        }
        assert_ne!(engine::file_revision(&source).unwrap(), revision, "{case}");
        let same = matches!(other, Other::Touched | Other::SameBytes);

        match command {
            Command::SaveAs | Command::CleanSaveAs => {}
            Command::Ocr => {
                let basis = edits.ocr_basis().unwrap();
                let candidate = dir.join("candidate.pdf");
                std::fs::copy(&basis.input, &candidate).unwrap();
                let adopted =
                    edits.adopt_ocr(&basis, &revision, &candidate, &Default::default(), &|| {
                        false
                    });
                // From a copy the run read the pages that were opened, else what the other program wrote.
                assert_eq!(
                    adopted.is_ok(),
                    same || basis.expected.is_some(),
                    "{case}: {:?}",
                    adopted.err()
                );
                continue;
            }
            Command::SaveThenSaveAs => {
                let saved = edits.save(None, &revision, &pages);
                if same {
                    saved.unwrap_or_else(|error| panic!("{case}: {error:?}"));
                    assert_eq!(words(&source), (2, 0), "{case}");
                    assert!(has_note(&source) && !edits.dirty(), "{case}");
                    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "{case}");
                    continue;
                }
                let code = saved.unwrap_err().code;
                assert!(
                    matches!(code.as_str(), "conflict" | "revision"),
                    "{case}: {code}"
                );
                assert!(edits.dirty(), "{case}");
            }
            Command::PageThenSaveAs => {
                let op = PageOp::Rotate {
                    pages: vec![0],
                    angle: 90,
                };
                let done = edits
                    .begin_pages(op, &revision, pages.into())
                    .unwrap()
                    .run();
                let turned = edits.finish_pages(done);
                assert_eq!(
                    turned.is_ok(),
                    same || other == Other::Replaced || copied(&edits),
                    "{case}"
                );
                if same {
                    // The next plain Save still knows the file.
                    edits
                        .save(None, &revision, &pages)
                        .unwrap_or_else(|error| panic!("{case}: {error:?}"));
                    assert_eq!(words(&source), (2, 0), "{case}");
                    assert!(has_note(&source), "{case}");
                    continue;
                }
            }
        }
        let target = dir.join("copy.pdf");
        let saved = edits.save(Some(&target), &revision, &pages);
        assert_eq!(std::fs::read(&source).unwrap(), bytes, "{case}");
        if other == Other::Rewritten && !copied(&edits) {
            assert_eq!(saved.unwrap_err().code, "revision", "{case}");
            assert!(!target.exists(), "{case}");
            continue;
        }
        saved.unwrap_or_else(|error| panic!("{case}: {error:?}"));
        assert_eq!(words(&target), (2, 0), "{case}");
        assert_eq!(has_note(&target), command != Command::CleanSaveAs, "{case}");
    }
    std::fs::remove_dir_all(root).unwrap();
}

/// The file was replaced after a crash. The start shows what is there now, and Save must not replace it.
#[test]
#[ignore = "requires evb-engine beside the test executable"]
fn a_save_after_recovery_keeps_a_file_replaced_meanwhile() {
    let root = crate::store::testing::scratch("replaced-after-crash");
    let source = root.join("open.pdf");
    let mut opened = std::fs::read("tests/fixtures/print/marked-two-page.pdf").unwrap();
    // As long as the other program's.
    opened.extend(b"% the first\n");
    std::fs::write(&source, &opened).unwrap();
    let revision = engine::file_revision(&source).unwrap();
    let boxes = recovery::pages(&source);
    let pages = [boxes(0).unwrap(), boxes(1).unwrap()];
    let store = Store::open(&root.join("store")).unwrap();
    let mut edits = PilotEdit::new(source.clone(), Some(store.clone()));
    edits.import(vec![], &revision).unwrap();
    let mut note = NoteDraft::sticky(1, pages[1], [80., 700.], "#ffd400").unwrap();
    note.text = "Mine".into();
    edits.accept_sticky(note).unwrap();
    let permit = Arc::new(());
    // A private clone would restore the original PDF instead of reconciling with the replacement.
    store::fsio::NO_CLONE.set(true);
    edits
        .clone()
        .store_drafts(&revision, &Default::default(), &Arc::downgrade(&permit))
        .unwrap();
    store::fsio::NO_CLONE.set(false);
    assert!(!copied(&edits));
    let id = edits.directory_id().unwrap();
    drop(edits);
    let modified = std::fs::metadata(&source).unwrap().modified().unwrap();
    let replacement = root.join("replacement.pdf");
    std::fs::write(&replacement, other_program_pdf()).unwrap();
    std::fs::rename(&replacement, &source).unwrap();

    // Nothing is known of the opened bytes, and an older version left them. A file of another date does not
    // take the edits.
    as_an_older_version(&store, &id);
    touch(&source);
    let directory = DocumentDirectory::open(&store, &id).unwrap();
    let refused = PilotEdit::recover(source.clone(), &store, directory, "tab", |_| Some(pages[1]))
        .map(|_| ());
    assert_eq!(refused, Err(Unrecovered::OtherPages));
    // One of the same size and date can be the opened one: the edits show, and Save asks.
    let file = File::options().write(true).open(&source).unwrap();
    file.set_modified(modified).unwrap();
    drop(file);
    let directory = DocumentDirectory::open(&store, &id).unwrap();
    let (mut edits, _) =
        PilotEdit::recover(source.clone(), &store, directory, "tab", |_| Some(pages[1])).unwrap();
    let revision = engine::file_revision(&source).unwrap();
    edits
        .import(PilotEdit::read_annotations(&source).unwrap(), &revision)
        .unwrap();
    edits.remember_content(u64::MAX);
    let error = edits.save(None, &revision, &pages).unwrap_err();
    assert_eq!(error.code, "conflict");
    assert_eq!(std::fs::read(&source).unwrap(), other_program_pdf());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn large_placed_image_preserves_30_earlier_steps_in_undo_and_roundtrips_recovery() {
    let mut edits = PilotEdit::new("source.pdf".into(), None);

    // Perform 30 earlier annotation steps.
    for i in 0..30 {
        let mut note =
            NoteDraft::sticky(0, page(), [40. + i as f64 * 2., 700.], "#ffd400").unwrap();
        note.text = format!("Earlier note {i}");
        edits.accept_sticky(note).unwrap();
    }

    // Build a valid ~19 MiB PNG (base64 ~25.3 MiB, UTF-16 estimate ~50.7 MiB > 32 MiB ledger cap).
    let mut big_png = Vec::new();
    image::RgbaImage::from_pixel(2, 2, image::Rgba([0x25, 0x63, 0xeb, 0xff]))
        .write_to(
            &mut std::io::Cursor::new(&mut big_png),
            image::ImageFormat::Png,
        )
        .unwrap();
    big_png.resize(19 * 1024 * 1024, 0);

    let draft = PilotEdit::image_draft(0, page(), &big_png).unwrap();
    assert!(draft.fields["image"].get("dataBase64").is_none());
    let expected_arc = Arc::clone(draft.image_data.as_ref().expect("detached image bytes"));
    let image_id = edits.accept_image(draft).unwrap();
    assert!(edits.move_by(&image_id, 0.05, 0.05).unwrap());

    // Save payload still receives the full base64 bytes from the shared handle.
    let placed = edits.get(&image_id).unwrap();
    assert!(Arc::ptr_eq(
        &expected_arc,
        placed.image_data.as_ref().unwrap()
    ));
    let payload = kinds::payload(std::slice::from_ref(placed), &[], &[page()]).unwrap();
    assert_eq!(
        payload["placedImages"][0]["bytesBase64"].as_str(),
        Some(expected_arc.as_ref())
    );

    // Undo move, undo photo placement, and undo all 30 earlier notes.
    assert!(edits.undo());
    assert!(edits.undo());
    assert!(edits.get(&image_id).is_none());
    for step in (0..30).rev() {
        assert!(
            edits.undo(),
            "earlier step {step} must stay undoable after placing a 19 MiB photo"
        );
    }
    assert!(!edits.can_undo());
    assert_eq!(edits.live().count(), 0);

    // Redo everything and confirm a smaller placed image round-trips through recovery encoding/decoding.
    for _ in 0..32 {
        assert!(edits.redo());
    }
    assert_eq!(edits.live().count(), 31);
    assert!(Arc::ptr_eq(
        &expected_arc,
        edits.get(&image_id).unwrap().image_data.as_ref().unwrap()
    ));

    let mut small_edits = PilotEdit::new("source.pdf".into(), None);
    let mut small_png = Vec::new();
    image::RgbaImage::from_pixel(2, 2, image::Rgba([0x10, 0x80, 0x40, 0xff]))
        .write_to(
            &mut std::io::Cursor::new(&mut small_png),
            image::ImageFormat::Png,
        )
        .unwrap();
    let small_draft = PilotEdit::image_draft(0, page(), &small_png).unwrap();
    let small_b64 = small_draft.image_data_base64().unwrap().to_owned();
    let small_id = small_edits.accept_image(small_draft).unwrap();
    let encoded = recovery::encode(&small_edits, &Default::default(), "doc-img", 1)
        .unwrap()
        .unwrap();
    let manifest = crate::store::manifest::Manifest::new("pdf".to_owned(), None);
    let dir = std::path::PathBuf::from("/tmp/doc-img");
    let decoded = recovery::decode(&encoded, &dir, &manifest, "tab", |_| Some(page())).unwrap();
    assert_eq!(decoded.entities.len(), 1);
    assert_eq!(decoded.entities[0].identity.id, small_id);
    assert_eq!(
        decoded.entities[0].image_data_base64(),
        Some(small_b64.as_str())
    );
}

#[test]
fn ocr_does_not_date_an_unconfirmed_file_change_to_the_run() {
    for replaced_before_run in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.pdf");
        std::fs::write(&path, ORIGINAL).unwrap();
        let revision = engine::file_revision(&path).unwrap();
        let edits = PilotEdit::new(
            path.clone(),
            Some(Store::open(&dir.path().join("store")).unwrap()),
        );
        edits.remember_content(u64::MAX);
        if replaced_before_run {
            std::fs::write(&path, b"%PDF-1.7\n% another edition\n%%EOF\n").unwrap();
        }
        let basis = edits.ocr_basis().unwrap();
        let candidate = dir.path().join("candidate.pdf");
        std::fs::copy(&basis.input, &candidate).unwrap();
        if !replaced_before_run {
            std::fs::rename(&path, dir.path().join("moved.pdf")).unwrap();
        }
        let error = edits
            .adopt_ocr(
                &basis,
                &revision,
                &candidate,
                &NoteDrafts::default(),
                &|| false,
            )
            .unwrap_err();
        assert_eq!(error.code, "file-changed");
        assert!(error.message.contains("Could not confirm"));
        assert!(!edits.dirty());
    }
}

#[test]
fn full_scratch_never_sends_a_replacement_to_ocr_while_the_opening_copy_arrives() {
    let root = tempfile::tempdir().unwrap();
    let (source, _store, edits) = with_stored_note(root.path(), Copy::Absent);
    edits.remember_content(u64::MAX);
    let a = std::fs::read(&source).unwrap();
    let staged = edits.document.hold().as_ref().unwrap().copy_path();
    std::fs::write(&staged, &a).unwrap();
    let date = source.metadata().unwrap().modified().unwrap();
    let mut b = a.clone();
    b[10] ^= 1;
    std::fs::write(&source, b).unwrap();
    File::options()
        .write(true)
        .open(&source)
        .unwrap()
        .set_modified(date)
        .unwrap();
    store::drill::testing::stop_clock();
    let basis = edits.ocr_basis().unwrap();
    store::drill::testing::on("ocr-input", || Err(std::io::ErrorKind::StorageFull.into()));
    let input = basis.pin(|| true);
    store::drill::testing::clear();
    edits
        .document
        .hold()
        .as_mut()
        .unwrap()
        .adopt_copy(&staged)
        .unwrap();
    assert_eq!(input.unwrap_err().code, "temporary-disk-full");
    assert_eq!(std::fs::read(edits.ocr_basis().unwrap().input).unwrap(), a);
}

#[test]
fn ocr_cannot_replace_a_different_first_revision_that_arrived_during_handover() {
    let root = tempfile::tempdir().unwrap();
    let (source, _store, edits) = with_stored_note(root.path(), Copy::Absent);
    let revision = engine::file_revision(&source).unwrap();
    let basis = edits.ocr_basis().unwrap();
    let candidate = root.path().join("recognized.pdf");
    std::fs::copy(basis.pin(|| true).unwrap(), &candidate).unwrap();
    let mut other = std::fs::read(&source).unwrap();
    other[10] ^= 1;
    let during = DuringSave::new(edits.clone());
    let side = during.clone();
    let result = edits.apply_ocr(
        &basis,
        &revision,
        &candidate,
        || {
            let mut slot = edits.document.hold();
            let doc = slot.as_mut().unwrap();
            let staged = doc.copy_path();
            std::fs::write(&staged, &other).unwrap();
            doc.adopt_copy(&staged).unwrap();
            drop(slot);
            store::drill::testing::on("whole-read", move || {
                assert!(
                    side.is_written(),
                    "handover left notes without crash recovery"
                );
                Ok(())
            });
            Some(during)
        },
        None,
        &|| false,
    );
    store::drill::testing::clear();
    assert_eq!(result.unwrap_err().code, "file-changed");
    assert_eq!(
        std::fs::read(edits.ocr_basis().unwrap().input).unwrap(),
        other
    );
}

#[test]
fn ocr_selects_the_opened_pages_after_a_touch_and_keeps_a_no_text_verdict() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("source.pdf");
    std::fs::write(&path, ORIGINAL).unwrap();
    let edits = PilotEdit::new(path.clone(), None);
    edits.remember_content(u64::MAX);
    let basis = edits.ocr_basis().unwrap();
    let touch = |seconds| {
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds))
            .unwrap();
    };
    touch(400_000);
    let selected = basis.pin(|| true).unwrap();
    touch(500_000);
    assert!(edits.ocr_holds(&basis));
    let next = edits.ocr_basis().unwrap();
    let mut other = std::fs::read(&path).unwrap();
    other[10] ^= 1;
    std::fs::write(&path, other).unwrap();
    touch(500_000);
    assert_eq!(std::fs::read(selected).unwrap(), ORIGINAL);
    assert!(!edits.ocr_holds(&basis));
    assert!(next.pin(|| true).is_err());
}

/// macOS writes the date of the last use just after it handed over the file, which moves only the change
/// time. A large book has just a sample of its opening, or none if the date came first. OCR still reads it.
#[test]
fn ocr_reads_a_large_book_whose_change_time_alone_moved() {
    for (sampled, rewritten) in [(true, false), (false, false), (true, true)] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.pdf");
        std::fs::write(&path, ORIGINAL).unwrap();
        store::drill::testing::let_time_pass();
        let edits = PilotEdit::new(path.clone(), None);
        if sampled {
            edits.remember_sample(1);
        }
        assert_eq!(edits.document.sample.get().is_some(), sampled);
        let opened = witness::approval(&path).unwrap();
        let date = std::fs::metadata(&path).unwrap().modified().unwrap();
        while witness::approval(&path).unwrap() == opened {
            if rewritten {
                let mut other = ORIGINAL.to_vec();
                other[10] ^= 1;
                std::fs::write(&path, other).unwrap();
            }
            let file = File::options().write(true).open(&path).unwrap();
            file.set_modified(date).unwrap();
        }
        let basis = edits.ocr_basis().unwrap();
        assert_eq!(basis.pin(|| true).is_err(), rewritten);
        store::drill::testing::clear();
        assert!(rewritten || edits.ocr_holds(&basis));
    }
}

#[test]
fn ocr_applies_only_to_the_pinned_bytes_even_when_the_date_changes() {
    for (changed, touched, should_apply) in [
        (false, false, true),
        (false, true, true),
        (true, true, false),
        (true, false, false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.pdf");
        std::fs::write(&path, ORIGINAL).unwrap();
        let revision = engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(
            path.clone(),
            Some(Store::open(&dir.path().join("store")).unwrap()),
        );
        edits.remember_content(u64::MAX);
        let basis = edits.ocr_basis().unwrap();
        let pinned = basis.pin(|| true).unwrap();
        let date = std::fs::metadata(&path).unwrap().modified().unwrap();
        if changed {
            let mut other = std::fs::read(&path).unwrap();
            other[10] ^= 1;
            std::fs::write(&path, other).unwrap();
            File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(date)
                .unwrap();
            assert_eq!(engine::file_revision(&path).unwrap(), revision);
        }
        if touched {
            let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            file.set_modified(
                std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(400_000),
            )
            .unwrap();
        }
        assert_eq!(std::fs::read(pinned).unwrap(), ORIGINAL);
        let candidate = dir.path().join("candidate.pdf");
        std::fs::write(&candidate, ORIGINAL).unwrap();
        let result = edits.adopt_ocr(
            &basis,
            &revision,
            &candidate,
            &NoteDrafts::default(),
            &|| false,
        );
        assert_eq!(
            result.is_ok(),
            should_apply,
            "candidate adoption on mutable source changed={changed}, touched={touched}: {result:?}"
        );
        match result {
            Ok(adopted) => {
                edits.ocr_adopted(adopted);
                assert!(edits.dirty());
            }
            Err(error) => assert_eq!(error.code, "file-changed"),
        }
    }
}

#[test]
fn recovery_refuses_a_rewrite_during_a_weakly_stamped_copy() {
    use crate::store::drill::testing as drill;
    let root = tempfile::tempdir().unwrap();
    let (source, store, edits) = with_stored_note(root.path(), Copy::Absent);
    let id = edits.directory_id().unwrap();
    drop(edits);
    as_an_older_version(&store, &id);
    let original = std::fs::read(&source).unwrap();
    let mut bytes = original.clone();
    bytes[10] ^= 1;
    replace_preserving_time(&source, &bytes);
    let directory = DocumentDirectory::open(&store, &id).unwrap();
    let path = source.clone();
    drill::on(
        "change-time",
        || Err(std::io::ErrorKind::Unsupported.into()),
    );
    drill::on("recovery-copy", move || {
        let modified = path.metadata()?.modified()?;
        std::fs::write(&path, &original)?;
        File::options()
            .write(true)
            .open(&path)?
            .set_modified(modified)
    });
    let recovered = PilotEdit::recover(source, &store, directory, "tab", |_| Some(page()));
    drill::clear();
    assert!(matches!(recovered, Err(Unrecovered::Failed(_))));
    assert!(
        DocumentDirectory::open(&store, &id)
            .unwrap()
            .drafts()
            .unwrap()
            .is_some()
    );
}

#[test]
fn recovered_input_survives_replacement_before_inventory_and_save_as() {
    let root = tempfile::tempdir().unwrap();
    let (source, store, edits) = with_stored_note(root.path(), Copy::Absent);
    let id = edits.directory_id().unwrap();
    drop(edits);
    as_an_older_version(&store, &id);
    let mut bytes = std::fs::read(&source).unwrap();
    let replace = |bytes: &[u8]| replace_preserving_time(&source, bytes);
    bytes[10] ^= 1;
    replace(&bytes);
    let directory = DocumentDirectory::open(&store, &id).unwrap();
    let (edits, _, _) =
        PilotEdit::recover_reading(source.clone(), &store, directory, "tab", |input| {
            assert_eq!(std::fs::read(input).unwrap(), bytes);
            |i| (i < 3).then(page)
        })
        .unwrap();
    assert!(edits.changed_since_crash());
    let mut intervening = bytes.clone();
    intervening[11] ^= 1;
    replace(&intervening);

    let input = edits.projection().working;
    let view = input.as_ref().map_or(&source, |lease| &lease.path);
    assert_eq!(std::fs::read(view).unwrap(), bytes);

    let mut held = edits.document.hold();
    let base = edits.document.base(held.as_mut().unwrap(), None).unwrap();
    assert_eq!(std::fs::read(&base.path).unwrap(), bytes);
    base.check().unwrap();
    assert_eq!(std::fs::read(&source).unwrap(), intervening);
}

#[test]
fn ocr_p10_review_recovered_no_copy_doc_rejects_second_external_change() {
    for overwrite in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let pages = |index| {
            (index < 3).then_some(PageBox {
                view_box: [0., 0., 612., 792.],
                rotation: 0,
                user_unit: 1.,
            })
        };
        let (source, store, edits) = with_stored_note(root.path(), Copy::Absent);
        assert!(!copied(&edits));
        let id = edits.directory_id().unwrap();
        drop(edits);
        // In a record of an older version another file of the same size and time takes the edits.
        as_an_older_version(&store, &id);
        let modified = std::fs::metadata(&source).unwrap().modified().unwrap();
        let mut bytes = std::fs::read(&source).unwrap();
        bytes[10] ^= 1;
        let other = root.path().join("other.pdf");
        std::fs::write(&other, bytes).unwrap();
        let file = File::options().write(true).open(&other).unwrap();
        file.set_modified(modified).unwrap();
        drop(file);
        std::fs::rename(&other, &source).unwrap();
        let directory = DocumentDirectory::open(&store, &id).unwrap();
        let (edits, notes) =
            PilotEdit::recover(source.clone(), &store, directory, "tab", pages).unwrap();
        assert!(edits.changed_since_crash());
        let rev = engine::file_revision(&source).unwrap();
        let basis = edits.ocr_basis().unwrap();
        assert_eq!(basis.file_revision.as_deref(), Some(rev.as_str()));
        let candidate = root.path().join("candidate.pdf");
        std::fs::copy(&source, &candidate).unwrap();
        if overwrite {
            std::fs::write(&source, b"%PDF-1.7\nexternal rewrite during this OCR\n").unwrap();
            assert_ne!(engine::file_revision(&source).unwrap(), rev);
        }
        let got = edits.adopt_ocr(&basis, &rev, &candidate, &notes, &|| false);
        assert_eq!(
            got.is_ok(),
            !overwrite,
            "recovered OCR source changed after start = {overwrite}: {got:?}"
        );
    }
}

#[test]
fn late_inventory_keeps_a_failed_edit_while_ocr_waits_for_the_window() {
    use std::{sync::mpsc, time::Duration};
    let root = tempfile::tempdir().unwrap();
    let (source, store, edits) = with_stored_note(root.path(), Copy::Background);
    let id = edits.directory_id().unwrap();
    drop(edits);
    let directory = DocumentDirectory::open(&store, &id).unwrap();
    let record =
        std::fs::read(directory.path(directory.snapshot().drafts.as_ref().unwrap())).unwrap();
    let (mut edits, _) =
        PilotEdit::recover(source.clone(), &store, directory, "right", |_| Some(page())).unwrap();
    // An orphaned editor whose image bytes are missing cannot be replayed.
    let mut note = NoteDraft::sticky(0, page(), [50., 70.], "#ffd400").unwrap();
    Arc::make_mut(&mut note.base).kind = Kind::PlacedImage;
    edits
        .late
        .push(late_edits::LateEdit::of_note(note).unwrap());
    let revision = engine::file_revision(&source).unwrap();
    let basis = edits.ocr_basis().unwrap();
    let candidate = root.path().join("recognized.pdf");
    std::fs::write(&candidate, crate::whiteboard::build_blank_pdf(2)).unwrap();
    let (ask, asked) = mpsc::channel();
    let (send, reply) = mpsc::channel();
    let limit = Duration::from_secs(5);
    let worker = edits.clone();
    std::thread::scope(|scope| {
        let revision = &revision;
        let task = scope.spawn(move || {
            worker.apply_ocr(
                &basis,
                revision,
                &candidate,
                || {
                    ask.send(()).unwrap();
                    reply.recv_timeout(limit).ok()
                },
                None,
                &|| false,
            )
        });
        asked.recv_timeout(limit).unwrap();
        edits
            .import_with_pages(vec![], revision, &[page(); 2])
            .unwrap();
        let kept = store::installed::left_out::name_again(store.root(), &id).unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(std::fs::read(&kept[0]).unwrap(), record);
        let during = DuringSave::new(edits.clone());
        let _ = during.update(edits.clone(), Default::default());
        assert!(
            send.send(during).is_ok(),
            "inventory could not finish before the handover timed out"
        );
        let adopted = task.join().unwrap().unwrap();
        edits.ocr_adopted(adopted);
        assert_eq!(edits.file_revision(), adopted.after);
    });
}

#[test]
fn ocr_accepts_the_background_copy_but_rechecks_the_proven_destination() {
    for replace in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let (source, _store, edits) = with_stored_note(root.path(), Copy::Absent);
        let revision = engine::file_revision(&source).unwrap();
        let basis = edits.ocr_basis().unwrap();
        assert!(basis.expected.is_none());
        assert_ne!(basis.pin(|| true).unwrap(), &source);
        let candidate = root.path().join("recognized.pdf");
        std::fs::write(&candidate, crate::whiteboard::build_blank_pdf(2)).unwrap();
        let result = edits.apply_ocr(
            &basis,
            &revision,
            &candidate,
            || {
                edits.keep_copy_with(&mut Default::default(), |_, _| true, |_| None);
                assert!(copied(&edits));
                if replace {
                    let date = std::fs::metadata(&source).unwrap().modified().unwrap();
                    let mut bytes = std::fs::read(&source).unwrap();
                    bytes[10] ^= 1;
                    std::fs::write(&source, bytes).unwrap();
                    File::options()
                        .write(true)
                        .open(&source)
                        .unwrap()
                        .set_modified(date)
                        .unwrap();
                    assert_eq!(engine::file_revision(&source).unwrap(), revision);
                    // A distinct change time even on a coarse test filesystem.
                    store::drill::testing::stop_clock();
                }
                Some(DuringSave::new(edits.clone()))
            },
            None,
            &|| false,
        );
        store::drill::testing::clear();
        if replace {
            assert_eq!(result.unwrap_err().code, "file-changed");
            assert_eq!(edits.ocr_basis().unwrap().revision(), 1);
        } else {
            assert_eq!(result.unwrap().after, 2);
            assert_eq!(edits.ocr_basis().unwrap().revision(), 2);
        }
    }
}

#[test]
fn stopped_ocr_comparison_leaves_the_directory_free_and_cannot_commit_late() {
    use crate::store::reach::drills;
    use std::{
        sync::mpsc,
        time::{Duration, Instant},
    };
    let root = tempfile::tempdir().unwrap();
    let (source, _store, edits) = with_stored_note(root.path(), Copy::Absent);
    let revision = engine::file_revision(&source).unwrap();
    let basis = edits.ocr_basis().unwrap();
    assert_ne!(basis.pin(|| true).unwrap(), &source);
    let manifest = edits
        .document
        .hold()
        .as_ref()
        .unwrap()
        .path("manifest.json");
    let before = std::fs::read(&manifest).unwrap();
    let candidate = root.path().join("recognized.pdf");
    std::fs::write(&candidate, crate::whiteboard::build_blank_pdf(2)).unwrap();
    let stop = basis.stop.clone();
    let (signal, watching) = mpsc::channel();
    let (send, drive) = mpsc::channel();
    let limit = Duration::from_secs(5);
    let (done, answer) = mpsc::channel();
    let worker = edits.clone();
    let reader = std::thread::spawn(move || {
        let dead = drills::Dead::in_reads(&basis.input);
        send.send(dead).unwrap();
        drills::WATCHED.set(Some(signal));
        let result = worker.adopt_ocr(&basis, &revision, &candidate, &NoteDrafts::new(), &|| {
            basis.stop.stopped()
        });
        done.send(result).unwrap();
    });
    let drive = drive.recv_timeout(limit).unwrap();
    let alive = watching.recv_timeout(limit).unwrap();
    assert!(edits.document.directory.try_lock().is_ok());
    let since = Instant::now();
    stop.stop();
    assert_eq!(
        answer.recv_timeout(limit).unwrap().unwrap_err().code,
        "cancelled"
    );
    reader.join().unwrap();
    assert_eq!(std::fs::read(&manifest).unwrap(), before);
    drive.answer();
    while alive.upgrade().is_some() && since.elapsed() < limit {
        std::thread::yield_now();
    }
    assert!(alive.upgrade().is_none());
    assert_eq!(std::fs::read(&manifest).unwrap(), before);
}

#[test]
fn ocr_rechecks_stop_and_revision_before_writing_after_the_window_replies() {
    for stop in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let (source, _store, edits) = with_stored_note(root.path(), Copy::Background);
        let revision = engine::file_revision(&source).unwrap();
        let basis = edits.ocr_basis().unwrap();
        let candidate = root.path().join("recognized.pdf");
        std::fs::write(&candidate, crate::whiteboard::build_blank_pdf(2)).unwrap();
        let stopped = std::cell::Cell::new(false);
        let result = edits.apply_ocr(
            &basis,
            &revision,
            &candidate,
            || {
                if stop {
                    stopped.set(true);
                } else {
                    edits
                        .adopt_ocr(&basis, &revision, &candidate, &Default::default(), &|| {
                            false
                        })
                        .unwrap();
                }
                store::drill::testing::on("meanwhile", || panic!("stale handover wrote drafts"));
                Some(DuringSave::new(edits.clone()))
            },
            None,
            &|| stopped.get(),
        );
        store::drill::testing::clear();
        assert_eq!(
            result.unwrap_err().code,
            if stop { "cancelled" } else { "revision" }
        );
    }
}

#[test]
fn ocr_p10_aba_rejects_a_candidate_from_replaced_then_restored_source() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("document.pdf");
    std::fs::write(&path, ORIGINAL).unwrap();
    let revision = engine::file_revision(&path).unwrap();
    let edits = PilotEdit::new(
        path.clone(),
        Some(Store::open(&dir.path().join("store")).unwrap()),
    );
    edits.remember_content(u64::MAX);
    let basis = edits.ocr_basis().unwrap();
    // Another program rewrites the open PDF between preflight and recognition.
    let replacement = b"%PDF-1.7\n% another edition\n%%EOF\n";
    std::fs::write(&path, replacement).unwrap();
    let candidate = dir.path().join("candidate.pdf");
    std::fs::copy(&basis.input, &candidate).unwrap();
    assert_eq!(std::fs::read(&candidate).unwrap(), replacement);
    // Validation later sees the restored source with the same original bytes but a new file revision.
    std::fs::write(&path, ORIGINAL).unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(400_000))
        .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), ORIGINAL);
    assert_ne!(engine::file_revision(&path).unwrap(), revision);
    let outcome = edits.adopt_ocr(
        &basis,
        &revision,
        &candidate,
        &NoteDrafts::default(),
        &|| false,
    );
    assert_eq!(outcome.unwrap_err().code, "file-changed");
    assert_eq!(std::fs::read(&path).unwrap(), ORIGINAL);
    assert!(edits.working().is_none());
}

#[test]
fn assistant_delayed_label_update_cannot_restore_a_deleted_box() {
    delayed_agent_label(Some(true));
}

#[test]
fn assistant_delayed_label_update_cannot_overwrite_newer_text() {
    delayed_agent_label(Some(false));
}

#[test]
fn stop_save_during_layout_cannot_commit_a_text_box_update() {
    delayed_agent_label(None);
}

fn delayed_agent_label(delete: Option<bool>) {
    let mut edits = PilotEdit::new("sample.pdf".into(), None);
    let mut saved = entity(
        Kind::TextBox,
        0,
        None,
        json!({"text":"Original","rect":{"left":0.1,"top":0.2,"width":0.4,"height":0.3},"fontSize":14,"rotation":0,"color":"#000000"}),
    );
    saved.identity.pdf_ref = Some("12 0 R".into());
    saved.persisted_revision = 0;
    let id = saved.identity.id.clone();
    edits.import(vec![saved], "rev-1").unwrap();
    let original = edits.get(&id).unwrap().clone();
    let mut proposal = original.clone();
    proposal.fields["text"] = "Assistant".into();
    let prepare = || PreparedNote {
        document: edits.document.clone(),
        byte_revision: edits.bytes,
        entity: proposal.clone(),
        style: Default::default(),
        rect_before: None,
        appearance: Arc::new(Appearance {
            digest: "held".into(),
            document: "held".into(),
        }),
        bytes: vec![],
    };
    let mut live = edits.clone();
    live.accept_agent_note(prepare(), &original, &Default::default())
        .unwrap();
    assert_eq!(live.get(&id).unwrap().fields["text"], "Assistant");
    let Some(delete) = delete else {
        use crate::assistant::{
            scope::{Binding, Scopes, Turn},
            workspace::Guard,
        };
        let scopes = Scopes::default();
        let binding = Binding {
            leave_unsaved: false,
            session: "chat".into(),
            turn: scopes.next_turn(),
            window: 1,
            guard: Guard {
                tab_id: "a".into(),
                instance: Some(1),
                content: Some(edits.content().to_string()),
            },
        };
        scopes.bind(binding.clone());
        let turn = Turn::of(&scopes, &binding);
        assert!(!turn.over());
        let held = prepare();
        let before = edits.content();
        scopes.unbind("chat", binding.turn);
        assert!(turn.over());
        let result = edits.accept_agent_note(held, &original, &turn);
        assert_eq!(edits.get(&id), Some(&original));
        assert_eq!(edits.content(), before);
        assert!(result.is_err());
        return;
    };
    let held = prepare();
    if delete {
        edits.remove(&id).unwrap();
    } else {
        edits
            .update(&id, json!({"text":"Reader"}).as_object().unwrap().clone())
            .unwrap();
    }
    let before = edits.content();
    let result = edits.accept_agent_note(held, &original, &Default::default());
    if delete {
        assert!(edits.get(&id).is_none(), "deleted text box returned");
    } else {
        assert_eq!(edits.get(&id).unwrap().fields["text"], "Reader");
    }
    assert!(result.is_err());
    assert_eq!(edits.content(), before);
    assert!(edits.undo());
    assert_eq!(edits.get(&id).unwrap().fields["text"], "Original");
}

#[test]
fn late_label_text_does_not_republish_paint_in_the_old_color() {
    let mut edits = PilotEdit::new("source.pdf".into(), None);
    let original = entity(
        Kind::TextBox,
        0,
        None,
        json!({
            "text": "Before", "rect": {"left": 0.1, "top": 0.2, "width": 0.4, "height": 0.3},
            "fontSize": 14, "rotation": 0, "color": "#ff0000"
        }),
    );
    let id = original.identity.id.clone();
    edits.push(original.clone()).unwrap();
    let mut proposal = original;
    proposal.fields["text"] = "After".into();
    let held = PreparedNote {
        document: edits.document.clone(),
        byte_revision: edits.bytes,
        entity: proposal,
        style: Default::default(),
        rect_before: None,
        appearance: Arc::new(Appearance {
            digest: "red".into(),
            document: "red paint".into(),
        }),
        bytes: Vec::new(),
    };
    edits
        .update(
            &id,
            json!({"color": "#0000ff"}).as_object().unwrap().clone(),
        )
        .unwrap();
    edits.accept_note(held).unwrap();
    assert_eq!(edits.get(&id).unwrap().fields["text"], "After");
    assert_eq!(edits.get(&id).unwrap().fields["color"], "#0000ff");
    assert!(
        edits.appearances().is_empty(),
        "the display must not use the red label"
    );
    assert!(
        edits.stale_previews(),
        "the merged blue label needs a fresh preview"
    );
    // A display refusal for this merged state must survive the worker handoff.
    let mut refused = edits.clone();
    let asked = crate::history::semantic::Snapshot::from_entity(refused.get(&id).unwrap());
    refused.shaped.insert(id.clone(), Shaped::Refused(asked));
    edits.adopt_previews(&refused);
    assert!(edits.appearances().is_empty() && !edits.stale_previews());
    assert!(edits.undo());
    assert_eq!(edits.get(&id).unwrap().fields["text"], "Before");
    assert_eq!(edits.get(&id).unwrap().fields["color"], "#0000ff");
}

#[test]
fn preview_cache_invalidates_on_a_one_point_move_on_a_14400_pt_page() {
    let mut edits = PilotEdit::new("source.pdf".into(), None);
    let id = edits
        .create(
            Kind::TextBox,
            0,
            json!({"text": "Wide", "rect": {"left": 0.1, "top": 0.1, "width": 0.2, "height": 0.05},
                "fontSize": 14, "rotation": 0, "color": "#111827"}),
        )
        .unwrap();
    edits.appearances.insert(
        id.clone(),
        Arc::new(Appearance {
            digest: "shaped".into(),
            document: "pdf".into(),
        }),
    );
    edits.shaped.insert(
        id.clone(),
        Shaped::Ready(crate::history::semantic::Snapshot::from_entity(
            edits.get(&id).unwrap(),
        )),
    );
    assert!(!edits.stale_previews());

    // Moving by 1 pt on a 14,400 pt page invalidates the preview; Undo restores it.
    assert!(edits.move_by(&id, 1.0 / 14_400.0, 0.0).unwrap());
    assert!(edits.stale_previews());
    assert!(edits.appearances().is_empty());
    assert!(edits.undo());
    assert!(!edits.stale_previews());
    assert_eq!(edits.appearances()[0].digest, "shaped");
}

fn cr2_tree(levels: usize) -> Vec<Value> {
    let mut items = Vec::new();
    for level in (0..levels).rev() {
        items = vec![json!({"title":format!("Level {level}"),"pageIndex":0,
            "pageYRatio":0.0,"namedDest":null,"bold":false,"italic":false,
            "color":null,"items":items})];
    }
    items
}

#[test]
fn cr2_metadata_depth_limit_preserves_generation_and_history() {
    use crate::history::metadata::{Metadata, Opening};
    let mut edits = PilotEdit::new("source.pdf".into(), None);
    edits.import(vec![], "1").unwrap();
    edits.import_metadata(Metadata {
        bookmarks: Some(cr2_tree(63)),
        opening: Some(Opening(None)),
        ..Default::default()
    });
    let mut at_limit = edits.metadata().clone();
    at_limit.bookmarks = Some(cr2_tree(64));
    assert!(edits.set_metadata(at_limit.clone()).unwrap());
    let generation = edits.generation();
    let command = edits.last_command_key();
    let mut too_deep = at_limit.clone();
    too_deep.bookmarks = Some(cr2_tree(65));
    assert!(edits.set_metadata(too_deep).is_err());
    assert_eq!(edits.generation(), generation);
    assert_eq!(edits.last_command_key(), command);
    assert_eq!(edits.metadata(), &at_limit);
    assert!(edits.undo());
    assert_eq!(edits.metadata().bookmarks, Some(cr2_tree(63)));
    assert!(edits.redo());
    assert_eq!(edits.metadata(), &at_limit);
}

#[test]
fn cr2_deep_import_is_preserved_by_unrelated_metadata_and_undo() {
    use crate::history::metadata::{Metadata, Opening};
    let mut edits = PilotEdit::new("source.pdf".into(), None);
    edits.import(vec![], "1").unwrap();
    let deep = cr2_tree(80);
    edits.import_metadata(Metadata {
        bookmarks: Some(deep.clone()),
        opening: Some(Opening(None)),
        ..Default::default()
    });
    let mut next = edits.metadata().clone();
    next.opening = Some(Opening(Some(1)));
    assert!(edits.set_metadata(next.clone()).unwrap());
    assert!(!edits.bookmarks_dirty());
    assert!(edits.undo());
    assert_eq!(edits.metadata().bookmarks.as_ref(), Some(&deep));
    assert!(edits.redo());
    assert_eq!(edits.metadata(), &next);
    let mut deeper = next;
    deeper.bookmarks = Some(cr2_tree(81));
    assert!(edits.set_metadata(deeper).is_err());
}

#[test]
fn cr2_reducing_imported_outline_cannot_undo_to_unsaveable_depth() {
    use crate::history::{document::Settled, ledger::Direction, metadata::Metadata};
    let mut edits = PilotEdit::new("source.pdf".into(), None);
    edits.import(vec![], "1").unwrap();
    edits.import_metadata(Metadata {
        bookmarks: Some(cr2_tree(80)),
        ..Default::default()
    });
    let mut reduced = edits.metadata().clone();
    reduced.bookmarks = Some(cr2_tree(64));
    assert!(edits.set_metadata(reduced.clone()).unwrap());
    let generation = edits.generation();
    let command = edits.last_command_key();
    // The reduction Save is already captured and may change working bytes.
    let save = Arc::make_mut(&mut edits.history).begin_save(Some("1".into()));
    assert!(edits.step(Direction::Undo, false).is_err());
    assert_eq!(edits.generation(), generation);
    assert_eq!(edits.last_command_key(), command);
    assert_eq!(edits.metadata(), &reduced);
    assert!(!edits.can_redo());
    Arc::make_mut(&mut edits.history)
        .settle(save, Settled::Published(&[]))
        .unwrap();
    assert!(edits.step(Direction::Undo, false).is_err());
    assert_eq!(edits.generation(), generation);
    assert_eq!(edits.last_command_key(), command);
    assert_eq!(edits.metadata(), &reduced);
    assert!(!edits.dirty());
    assert!(!edits.can_redo());
}

/// An adopted result over a small file: one undoable file entry, without the engine.
fn with_file_entry(root: &std::path::Path) -> PilotEdit {
    let path = root.join("source.pdf");
    std::fs::write(&path, ORIGINAL).unwrap();
    let revision = engine::file_revision(&path).unwrap();
    let mut edits = PilotEdit::new(path, Some(Store::open(&root.join("store")).unwrap()));
    edits.import(Vec::new(), &revision).unwrap();
    let basis = edits.ocr_basis().unwrap();
    let candidate = root.join("candidate.pdf");
    std::fs::write(&candidate, [ORIGINAL, b"% searchable\n"].concat()).unwrap();
    let adopted = edits
        .adopt_ocr(
            &basis,
            &revision,
            &candidate,
            &NoteDrafts::default(),
            &|| false,
        )
        .unwrap();
    edits.ocr_adopted(adopted);
    edits
}

/// The UI thread begins and records a file step without the directory, which a worker can hold for long.
#[test]
fn undo_of_a_file_change_waits_for_a_worker_off_the_ui_thread() {
    use super::Step;
    use crate::history::ledger::Direction;
    let root = tempfile::tempdir().unwrap();
    let mut edits = with_file_entry(root.path());
    let document = edits.document.clone();
    let held = document.directory.lock().unwrap();
    let Step::File(ticket) = edits.begin_step(Direction::Undo, false).unwrap() else {
        panic!("a file step needs a worker");
    };
    assert!(ticket.belongs_to(&edits));
    let worker = std::thread::spawn(move || ticket.run());
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(!worker.is_finished());
    drop(held);
    let done = worker.join().unwrap();
    let held = document.directory.lock().unwrap();
    edits.finish_step(done).unwrap();
    drop(held);
    assert!(edits.can_redo() && !edits.dirty());
}

/// A worker holds the directory for as long as a drive takes. The window thread draws, begins a Save and closes
/// the document meanwhile.
#[test]
fn the_window_thread_never_waits_for_the_directory() {
    let root = tempfile::tempdir().unwrap();
    let mut edits = with_file_entry(root.path());
    let document = edits.document.clone();
    let before = edits.projection();
    let token = document.shown().token;
    let held = document.hold();
    let now = edits.projection();
    assert_eq!(now.destination, before.destination);
    assert_eq!(now.directory, before.directory);
    assert_eq!(now.version, before.version);
    let path = |working: Option<store::lease::ReadLease>| working.map(|lease| lease.path.clone());
    let working = path(before.working);
    assert!(working.is_some());
    assert_eq!(path(now.working), working);
    assert_eq!(path(edits.working()), working);
    assert!(!edits.is_away());
    assert_eq!(document.shown().token, token);
    assert!(edits.begin_save(None, "", Arc::from([]), false).is_ok());
    drop(held);
    assert_eq!(path(edits.working()), working);
}

/// The last view closes while the first draft still waits for the drive. Whoever makes the directory then
/// removes it.
#[test]
fn a_document_closed_during_its_first_draft_leaves_nothing() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source.pdf");
    std::fs::write(&source, ORIGINAL).unwrap();
    let store = Store::open(&root.path().join("store")).unwrap();
    let edits = PilotEdit::new(source.clone(), Some(store.clone()));
    let revision = engine::file_revision(&source).unwrap();
    let mut held = edits.document.hold();
    let (kept, unsettled) = edits.close(true).unwrap();
    assert!(kept.is_empty() && unsettled.is_none());
    ensure_directory(&mut held, &edits.document, &source, &revision).unwrap();
    assert_eq!(store.document_ids().unwrap().len(), 1);
    drop(held);
    assert!(store.document_ids().unwrap().is_empty());
    assert!(edits.projection().directory.is_none());
}

/// A Save whose outcome is not known closes without a look at the drive. The next start settles it: discarded
/// work is gone and the replaced version stays beside the file, and work nobody discarded comes back.
#[test]
fn closing_after_an_unsettled_save_leaves_the_drive_to_the_next_start() {
    use crate::store::{
        drill::{Forced, testing},
        reach::{self, drills},
    };
    use crate::workspace::checkpoint::{Checkpoints, holds_unsaved_work};
    for discarded in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let mut edits = with_file_entry(root.path());
        // In the first case the new bytes took the name, in the other one they did not.
        let points: &[&str] = match discarded {
            true => &["s4-exchange", "move-write-through", "move-linked"],
            false => &["s4-exchange", "s4-displaced"],
        };
        for point in points {
            testing::on(point, || Err(std::io::Error::other(Forced)));
        }
        let failed = edits.save(None, "", &[]);
        testing::clear();
        assert_eq!(failed.unwrap_err().code, "publication");
        let store = edits.document.store.clone().unwrap();
        let id = edits.projection().directory.unwrap();
        let file = edits.projection().destination;
        let is_settled = || {
            let manifest = store
                .root()
                .join("documents")
                .join(&id)
                .join("manifest.json");
            let manifest = std::fs::read(manifest).unwrap();
            store::manifest::decode_bytes(&manifest)
                .unwrap()
                .is_settled()
        };
        assert!(!is_settled());

        let drive = drills::Dead::new(&file);
        let (kept, unsettled) = edits.close(discarded).unwrap();
        assert!(kept.is_empty());
        assert_eq!(
            unsettled.map(|it| it.file()),
            discarded.then(|| file.clone())
        );
        drop(edits);
        assert!(!is_settled());

        let start = || Checkpoints::new(store.clone()).plan_claim().unwrap();
        assert!(reach::is_silent(&file));
        let offered = usize::from(!discarded);
        assert_eq!(start().documents(), offered);
        assert!(!is_settled());
        drive.answer();
        drills::next_start(&file);
        let claim = start();
        assert_eq!(claim.documents(), offered);
        assert_eq!(holds_unsaved_work(store.root(), &id), !discarded);
        assert_eq!(store.document_ids().unwrap().len(), offered);
        assert_eq!(claim.kept_originals.len(), usize::from(discarded));
        if discarded {
            let kept = std::fs::read(&claim.kept_originals[0].kept).unwrap();
            assert_eq!(kept, ORIGINAL);
        }
    }
}

/// An OCR result the store holds and the history does not yet: Undo would cross the wrong entry.
#[test]
fn undo_before_a_committed_result_is_recorded_can_be_tried_again() {
    use crate::history::ledger::Direction;
    let root = tempfile::tempdir().unwrap();
    let mut edits = with_file_entry(root.path());
    let basis = edits.ocr_basis().unwrap();
    let candidate = root.path().join("second.pdf");
    std::fs::copy(&basis.input, &candidate).unwrap();
    let adopted = edits
        .adopt_ocr(&basis, "", &candidate, &NoteDrafts::default(), &|| false)
        .unwrap();
    assert_eq!(edits.step(Direction::Undo, false).unwrap_err().code, "busy");
    edits.ocr_adopted(adopted);
    assert!(edits.step(Direction::Undo, false).unwrap());
    assert!(edits.can_undo() && edits.can_redo());
}

/// A Save can fail before or after its bytes took the name, or land without being recorded. Undo then works
/// on, a Discard after it leaves every version the file ever had, and another Save writes the undone bytes.
#[test]
fn undo_after_an_interrupted_save_loses_no_version() {
    use crate::history::ledger::Direction;
    use crate::store::drill::{Forced, testing};
    let changed = [ORIGINAL, b"% searchable\n"].concat();
    for (points, installed) in [
        (&["s4-exchange", "s4-displaced"][..], false),
        (&["s4-exchanged"], false),
        (&["s4-exchange", "move-write-through", "move-linked"], true),
        (&["s4-replaced"], true),
    ] {
        if cfg!(windows) && points == ["s4-exchanged"] {
            continue;
        }
        for shared in [true, false] {
            for discard in [true, false] {
                let case = format!("{points:?}, shared: {shared}, discard: {discard}");
                let root = tempfile::tempdir().unwrap();
                store::fsio::NO_CLONE.set(!shared);
                let mut edits = with_file_entry(root.path());
                let files = || {
                    let mut names = store::fsio::list(root.path()).unwrap();
                    names.retain(|name| name != "store" && name != "candidate.pdf");
                    names.sort();
                    names
                        .into_iter()
                        .map(|name| (name.clone(), std::fs::read(root.path().join(name)).unwrap()))
                        .collect::<Vec<_>>()
                };
                for point in points {
                    testing::on(point, || Err(std::io::Error::other(Forced)));
                }
                let failed = edits.save(None, "", &[]);
                testing::clear();
                store::fsio::NO_CLONE.set(false);
                assert_eq!(failed.unwrap_err().code, "publication", "{case}");

                assert_eq!(edits.step(Direction::Undo, false), Ok(true), "{case}");
                assert!(edits.can_redo(), "{case}");
                if let Some(working) = edits.working() {
                    assert_eq!(std::fs::read(&working.path).unwrap(), ORIGINAL, "{case}");
                }
                if discard {
                    let told = edits.retire(true).unwrap();
                    if points.contains(&"move-linked") {
                        let kept = root.path().join("source (original).pdf");
                        assert_eq!(told.len(), 1, "{case}");
                        assert_eq!(
                            told[0].kept.canonicalize().unwrap(),
                            kept.canonicalize().unwrap(),
                            "{case}"
                        );
                    }
                    let expected = if installed {
                        named(&[
                            ("source (original).pdf", ORIGINAL),
                            ("source.pdf", &changed),
                        ])
                    } else {
                        named(&[("source.pdf", ORIGINAL)])
                    };
                    assert_eq!(files(), expected, "{case}");
                    continue;
                }
                if edits.dirty() {
                    edits.save(None, "", &[]).unwrap();
                }
                let kept = [("source (original).pdf", ORIGINAL)];
                let kept = if installed { &kept[..] } else { &[] };
                let with = |bytes| named(&[kept, &[("source.pdf", bytes)]].concat());
                assert_eq!(files(), with(ORIGINAL), "{case}");
                // The version the failed Save wrote is still one step away.
                assert_eq!(edits.step(Direction::Redo, false), Ok(true), "{case}");
                edits.save(None, "", &[]).unwrap();
                assert_eq!(files(), with(&changed), "{case}");
            }
        }
    }
}

/// The settling of the first Save must not remove the version it replaced while a Discard can still follow:
/// after Undo, another Save can fail too, or the app can crash.
#[test]
fn a_discard_after_undo_and_a_second_failure_keeps_the_original() {
    use crate::history::ledger::Direction;
    use crate::store::drill::{Forced, testing};
    let changed = [ORIGINAL, b"% searchable\n"].concat();
    let fail = |point: &str| testing::on(point, || Err(std::io::Error::other(Forced)));
    for crash in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let mut edits = with_file_entry(root.path());
        fail("s4-replaced");
        edits.save(None, "", &[]).unwrap_err();
        testing::clear();
        assert!(edits.step(Direction::Undo, false).unwrap());
        if crash {
            let id = edits.directory_id().unwrap();
            drop(edits);
            let store = Store::open(&root.path().join("store")).unwrap();
            let directory = DocumentDirectory::open(&store, &id).unwrap();
            directory.remove().unwrap();
        } else {
            fail("s3-copied");
            edits.save(None, "", &[]).unwrap_err();
            testing::clear();
            edits.retire(true).unwrap();
        }
        let read = |name: &str| std::fs::read(root.path().join(name)).ok();
        assert_eq!(
            read("source.pdf").as_ref(),
            Some(&changed),
            "crash: {crash}"
        );
        assert_eq!(
            read("source (original).pdf").as_deref(),
            Some(ORIGINAL),
            "crash: {crash}"
        );
    }
}

/// Some volumes give a renamed file another id. The version an unfinished Save wrote there is still known by
/// its content, so a touch of the timestamp is not another program's change.
#[test]
fn redo_knows_the_unfinished_save_on_a_volume_that_renumbers_files() {
    use crate::history::ledger::Direction;
    use crate::store::drill::{Forced, testing};
    let changed = [ORIGINAL, b"% searchable\n"].concat();
    let root = tempfile::tempdir().unwrap();
    let mut edits = with_file_entry(root.path());
    let path = root.path().join("source.pdf");
    let renamed = path.clone();
    testing::on("s4-replaced", move || {
        let modified = std::fs::metadata(&renamed)?.modified()?;
        let other = renamed.with_file_name("renumbered.pdf");
        std::fs::write(&other, std::fs::read(&renamed)?)?;
        File::options()
            .write(true)
            .open(&other)?
            .set_modified(modified)?;
        std::fs::rename(&other, &renamed)?;
        Err(std::io::Error::other(Forced))
    });
    edits.save(None, "", &[]).unwrap_err();
    testing::clear();
    assert!(edits.step(Direction::Undo, false).unwrap());
    testing::on("s3-copied", || Err(std::io::Error::other(Forced)));
    edits.save(None, "", &[]).unwrap_err();
    testing::clear();

    let file = File::options().write(true).open(&path).unwrap();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
    file.set_modified(later).unwrap();
    drop(file);
    assert_eq!(edits.step(Direction::Redo, false), Ok(true));
    assert_eq!(std::fs::read(&path).unwrap(), changed);
    assert!(edits.step(Direction::Undo, false).unwrap());
    edits.save(None, "", &[]).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), ORIGINAL);
}

/// A sync program copies the file to a new one with the same time. With the same bytes that is no change by
/// another program, and Save works; other bytes under that size and time are one.
#[test]
fn a_save_knows_the_same_bytes_in_a_new_file() {
    let changed = [ORIGINAL, b"% searchable\n"].concat();
    for same in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let mut edits = with_file_entry(root.path());
        let path = root.path().join("source.pdf");
        let mut bytes = ORIGINAL.to_vec();
        if !same {
            *bytes.last_mut().unwrap() ^= 1;
        }
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        let copy = root.path().join("copy.pdf");
        std::fs::write(&copy, &bytes).unwrap();
        let file = File::options().write(true).open(&copy).unwrap();
        file.set_modified(modified).unwrap();
        drop(file);
        std::fs::rename(&copy, &path).unwrap();

        let saved = edits.save(None, "", &[]);
        if same {
            assert_eq!(saved, Ok(super::Saved::Done));
            assert_eq!(std::fs::read(&path).unwrap(), changed);
        } else {
            let error = saved.unwrap_err();
            // Without a reason the notice says that the book itself changed on the disk.
            assert_eq!((&*error.code, error.user_reason), ("conflict", None));
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
        assert!(!root.path().join("source (original).pdf").exists());
    }
}

/// Without any Undo: more edits after a Save reported as failed, and a second failure. A Discard then
/// leaves the original too, not only what the first Save wrote.
#[test]
fn a_discard_after_two_failed_saves_keeps_the_original() {
    use crate::store::drill::{Forced, testing};
    let first = [ORIGINAL, b"% searchable\n"].concat();
    let second = [ORIGINAL, b"% searchable again\n"].concat();
    for (point, installed) in [("s3-copied", &first), ("s4-replaced", &second)] {
        let root = tempfile::tempdir().unwrap();
        let mut edits = with_file_entry(root.path());
        testing::on("s4-replaced", || Err(std::io::Error::other(Forced)));
        edits.save(None, "", &[]).unwrap_err();
        testing::clear();
        let basis = edits.ocr_basis().unwrap();
        let candidate = root.path().join("candidate.pdf");
        std::fs::write(&candidate, &second).unwrap();
        let adopted = edits
            .adopt_ocr(&basis, "", &candidate, &NoteDrafts::default(), &|| false)
            .unwrap();
        edits.ocr_adopted(adopted);
        testing::on(point, || Err(std::io::Error::other(Forced)));
        edits.save(None, "", &[]).unwrap_err();
        testing::clear();
        edits.retire(true).unwrap();
        let read = |name: &str| std::fs::read(root.path().join(name)).ok();
        assert_eq!(read("source.pdf").as_ref(), Some(installed), "{point}");
        assert_eq!(
            read("source (original).pdf").as_deref(),
            Some(ORIGINAL),
            "{point}"
        );
    }
}

/// The record of a staged copy that could not be removed stays after a Save that changed nothing. It is no
/// reason to refuse Undo or to name another program, and it does not hide a real change by one.
#[test]
fn undo_goes_on_over_the_record_of_a_staged_copy() {
    use crate::history::ledger::Direction;
    use crate::store::drill::{Forced, testing};
    let changed = [ORIGINAL, b"% searchable\n"].concat();
    let foreign = b"%PDF-1.7\n% another program\n%%EOF\n";
    for conflict in [false, true] {
        for then in ["save", "discard", "foreign"] {
            let case = format!("conflict: {conflict}, then: {then}");
            let root = tempfile::tempdir().unwrap();
            let mut edits = with_file_entry(root.path());
            let path = root.path().join("source.pdf");
            testing::on("staged-removal", || Err(std::io::Error::other(Forced)));
            if conflict {
                // Another program writes the file during the Save, and then puts the version before back.
                let racing = path.clone();
                testing::on("s3-staged", move || std::fs::write(&racing, foreign));
            } else {
                testing::on("s3-copied", || Err(std::io::Error::other(Forced)));
            }
            let failed = edits.save(None, "", &[]).unwrap_err();
            testing::clear();
            assert_eq!(failed.code == "conflict", conflict, "{case}");
            let recorded = |edits: &PilotEdit| {
                let directory = edits.document.directory.lock().unwrap();
                directory
                    .as_ref()
                    .unwrap()
                    .snapshot()
                    .pending_publish
                    .is_some()
            };
            assert!(recorded(&edits), "{case}");
            if conflict {
                let refused = edits.step(Direction::Undo, false).unwrap_err();
                assert_eq!(refused.code, "file-changed", "{case}");
                std::fs::write(&path, ORIGINAL).unwrap();
            }
            for direction in [Direction::Undo, Direction::Redo, Direction::Undo] {
                assert_eq!(edits.step(direction, false), Ok(true), "{case}");
            }
            assert!(recorded(&edits), "{case}");
            let mut expected = ORIGINAL;
            match then {
                "save" => {
                    assert_eq!(edits.step(Direction::Redo, false), Ok(true), "{case}");
                    edits.save(None, "", &[]).unwrap();
                    assert!(!edits.dirty(), "{case}");
                    expected = &changed;
                }
                "foreign" => {
                    std::fs::write(&path, foreign).unwrap();
                    let refused = edits.step(Direction::Redo, false).unwrap_err();
                    assert_eq!(refused.code, "file-changed", "{case}");
                    expected = foreign;
                    drop(edits.retire(true).unwrap());
                }
                _ => drop(edits.retire(true).unwrap()),
            }
            let mut names = store::fsio::list(root.path()).unwrap();
            names.sort();
            assert_eq!(names, ["candidate.pdf", "source.pdf", "store"], "{case}");
            assert_eq!(std::fs::read(&path).unwrap(), expected, "{case}");
        }
    }
}

#[test]
fn an_unadopted_copy_leaves_the_original_dirty_until_saved() {
    use crate::store::drill::{Forced, testing};
    let root = tempfile::tempdir().unwrap();
    let mut edits = with_file_entry(root.path());
    let source = root.path().join("source.pdf");
    let copy = root.path().join("copy.pdf");
    let changed = [ORIGINAL, b"% searchable\n"].concat();
    let target = copy.clone();
    testing::on("commit", move || {
        if target.exists() {
            return Err(std::io::Error::other(Forced));
        }
        Ok(())
    });
    let saved = edits.save(Some(&copy), "", &[]);
    testing::clear();
    assert_eq!(saved, Ok(Saved::Unadopted));
    assert_eq!(std::fs::read(&copy).unwrap(), changed);
    assert_eq!(std::fs::read(&source).unwrap(), ORIGINAL);
    assert!(edits.dirty());
    edits.save(None, "", &[]).unwrap();
    assert!(!edits.dirty());
    assert_eq!(std::fs::read(source).unwrap(), changed);
    assert_eq!(std::fs::read(copy).unwrap(), changed);
}

/// A Save that landed but could not be recorded is the document's own: Undo goes on. Once another program
/// writes over it, even with the same size and time, Undo is refused.
#[test]
fn undo_knows_an_unrecorded_save_from_another_programs_file() {
    use crate::history::ledger::Direction;
    use crate::store::drill::{Forced, testing};
    let changed = [ORIGINAL, b"% searchable\n"].concat();
    for foreign in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let mut edits = with_file_entry(root.path());
        testing::on("s4-replaced", || {
            testing::on("commit", || Err(std::io::Error::other(Forced)));
            Ok(())
        });
        let saved = edits.save(None, "", &[]);
        testing::clear();
        assert_eq!(saved.unwrap(), Saved::Unacknowledged);
        let path = root.path().join("source.pdf");
        assert_eq!(std::fs::read(&path).unwrap(), changed);
        if foreign {
            let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
            let mut other = changed.clone();
            other[10] ^= 1;
            std::fs::write(&path, &other).unwrap();
            let file = File::options().write(true).open(&path).unwrap();
            file.set_modified(modified).unwrap();
            drop(file);
            let error = edits.step(Direction::Undo, false).unwrap_err();
            assert_eq!(error.code, "file-changed");
            assert!(edits.can_undo());
            assert_eq!(std::fs::read(&path).unwrap(), other);
        } else {
            assert!(edits.step(Direction::Undo, false).unwrap());
            assert!(edits.dirty() && edits.can_redo());
            edits.save(None, "", &[]).unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), ORIGINAL);
        }
    }
}

/// Each kept file is counted once, as the store has it, for the bound on what Undo may take.
#[test]
fn the_history_knows_what_its_revisions_take() {
    let root = tempfile::tempdir().unwrap();
    let edits = with_file_entry(root.path());
    let directory = edits.document.directory.lock().unwrap();
    let directory = directory.as_ref().unwrap();
    let current = directory.snapshot().current.as_ref().unwrap();
    let sizes = edits.document.revision_bytes.lock().unwrap();
    assert_eq!(sizes.get(&current.id), Some(&current.length));
    assert_eq!(*sizes, directory.revision_bytes());
}

#[test]
fn undo_without_its_revision_is_refused_and_keeps_the_timeline() {
    use crate::history::ledger::Direction;
    let root = tempfile::tempdir().unwrap();
    let mut edits = with_file_entry(root.path());
    // Until a Save, the store keeps the copy of what the file holds, whatever the history names.
    edits.save(None, "", &[]).unwrap();
    edits
        .document
        .directory
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .retain(&[])
        .unwrap();
    let (bytes, generation) = (edits.bytes(), edits.generation());
    for _ in 0..2 {
        assert_eq!(
            edits.step(Direction::Undo, false).unwrap_err().code,
            "history-revision"
        );
    }
    assert!(edits.can_undo() && !edits.can_redo());
    assert_eq!((edits.bytes(), edits.generation()), (bytes, generation));
}

/// A crash leaves changed bookmarks, and the next start cannot read the catalog: they stay stored, are not
/// shown or written, and come back once a start can read it.
#[test]
fn recovered_metadata_waits_until_the_catalog_can_be_read() {
    use crate::history::metadata::{Metadata, Opening, normalize};
    let root = store::testing::scratch("metadata-waits");
    let source = root.join("open.pdf");
    std::fs::write(&source, b"%PDF-1.7\nthe opened version\n").unwrap();
    let store = Store::open(&root.join("store")).unwrap();
    let revision = engine::file_revision(&source).unwrap();
    let pages = |index: u32| (index < 4).then(page);
    let read = Metadata {
        labels: Some(normalize(&[], 4)),
        bookmarks: Some(Vec::new()),
        opening: Some(Opening(None)),
    };
    let persist = |edits: &PilotEdit| {
        let permit = Arc::new(());
        edits
            .clone()
            .store_drafts(&revision, &Default::default(), &Arc::downgrade(&permit))
            .unwrap();
    };

    let mut edits = PilotEdit::new(source.clone(), Some(store.clone()));
    edits.import(vec![], &revision).unwrap();
    edits.import_metadata(read.clone());
    let changed = Metadata {
        bookmarks: Some(cr2_tree(1)),
        opening: Some(Opening(Some(2))),
        ..read.clone()
    };
    assert!(edits.set_metadata(changed.clone()).unwrap());
    persist(&edits);
    let id = edits.directory_id().unwrap();
    drop(edits);

    let recover = |read: Metadata| {
        let directory = DocumentDirectory::open(&store, &id).unwrap();
        let (mut edits, _) =
            PilotEdit::recover(source.clone(), &store, directory, "tab", pages).unwrap();
        edits.import(vec![], &revision).unwrap();
        edits.import_metadata(read);
        edits
    };
    for _ in 0..2 {
        let mut edits = recover(Metadata::default());
        assert!(edits.dirty() && edits.metadata_waits());
        assert_eq!(edits.metadata(), &Metadata::default());
        let turn = PageOp::Rotate {
            pages: vec![0],
            angle: 90,
        };
        let four: Arc<[PageBox]> = vec![page(); 4].into();
        assert!(edits.begin_pages(turn, &revision, four.clone()).is_err());
        // The Save has nothing it could write.
        edits.save(None, &revision, &four).unwrap();
        assert!(edits.dirty() && edits.only_metadata_waits());
        persist(&edits);
    }
    let edits = recover(read);
    assert!(edits.dirty() && !edits.metadata_waits());
    assert_eq!(edits.metadata().opening, changed.opening);
    let shown = edits.metadata().bookmarks.as_ref().unwrap();
    assert_eq!(shown[0]["title"], "Level 0");
    drop(edits);
    std::fs::remove_dir_all(root).unwrap();
}

/// Unsaved work that is whole in the store opens while the drive of its file is silent. A plain Save writes
/// nothing then and works once the drive answers; Save As works at once.
#[test]
fn work_opens_and_saves_elsewhere_while_the_drive_of_its_file_is_silent() {
    use crate::store::reach::{self, drills};
    // Where the first Save goes, and what another program did to the file before its drive answers again.
    for case in ["elsewhere", "untouched", "changed", "removed"] {
        let elsewhere = case == "elsewhere";
        let root = store::testing::scratch(&format!("silent-save-{case}"));
        let store = Store::open(&root.join("store")).unwrap();
        let source = root.join("far.pdf");
        std::fs::write(&source, b"%PDF-1.4\n").unwrap();
        let mut directory = DocumentDirectory::create(
            &store,
            Name::File("far.pdf"),
            None,
            Init::Destination(&source),
        )
        .unwrap();
        directory
            .mutate(None, Mutation::new(Change::Append(b"an edit\n")))
            .unwrap();
        let id = directory.id().to_owned();
        // As the store spells it: Windows can have a short name for a folder on the way.
        let source = PathBuf::from(directory.snapshot().destination.clone().unwrap());
        drop(directory);
        let edited = b"%PDF-1.4\nan edit\n";

        let drive = drills::Dead::new(&source);
        assert!(reach::is_silent(&source));
        let directory = DocumentDirectory::open(&store, &id).unwrap();
        let (edits, _) =
            PilotEdit::recover(source.clone(), &store, directory, "tab", |_| None).unwrap();
        assert!(edits.is_away() && edits.dirty());
        assert!(!edits.changed_since_crash() && !edits.on_earlier_version());
        let shown = edits.working().unwrap();
        assert_eq!(std::fs::read(&shown.path).unwrap(), edited);

        let save = |save_as: Option<&Path>| save_as_it_is(&edits, save_as);
        assert_eq!(save(None).unwrap_err(), "drive-silent");
        assert_eq!(std::fs::read(&source).unwrap(), b"%PDF-1.4\n");
        if elsewhere {
            let other = root.join("near.pdf");
            assert_eq!(save(Some(&other)), Ok(()));
            assert_eq!(std::fs::read(&other).unwrap(), edited);
            assert_eq!(std::fs::read(&source).unwrap(), b"%PDF-1.4\n");
        }
        let others = b"%PDF-1.4\nof another program\n";
        match case {
            "changed" => std::fs::write(&source, others).unwrap(),
            "removed" => std::fs::remove_file(&source).unwrap(),
            _ => {}
        }
        drive.answer();
        match case {
            "untouched" => {
                assert_eq!(save(None), Ok(()));
                assert_eq!(std::fs::read(&source).unwrap(), edited);
            }
            "changed" | "removed" => {
                // The drive answers, so a second try is no different from the first.
                for _ in 0..2 {
                    assert_eq!(save(None).unwrap_err(), "conflict", "{case}");
                    let now = std::fs::read(&source).ok();
                    assert_eq!(now, (case == "changed").then(|| others.to_vec()));
                }
                let other = root.join("near.pdf");
                assert_eq!(save(Some(&other)), Ok(()), "{case}");
                assert_eq!(std::fs::read(&other).unwrap(), edited);
            }
            _ => {}
        }
        drills::next_start(&source);
        drop(shown);
        drop(edits);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn save_as_from_a_working_revision_probes_the_source_drive_once() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(&root.path().join("store")).unwrap();
    let source = root.path().join("far.pdf");
    let target = root.path().join("near.pdf");
    std::fs::write(&source, ORIGINAL).unwrap();
    let revision = engine::file_revision(&source).unwrap();
    let mut directory = DocumentDirectory::create(
        &store,
        Name::File("far.pdf"),
        None,
        Init::Destination(&source),
    )
    .unwrap();
    directory
        .mutate(None, Mutation::new(Change::Append(b"an edit\n")))
        .unwrap();
    let source = PathBuf::from(directory.snapshot().destination.clone().unwrap());
    let (mut edits, _) =
        PilotEdit::recover(source.clone(), &store, directory, "tab", |_| None).unwrap();
    let probes = store::reach::drills::count_looks(&source, || {
        edits.save(Some(&target), &revision, &[]).unwrap();
    });
    assert_eq!(std::fs::read(&source).unwrap(), ORIGINAL);
    assert_eq!(
        std::fs::read(target).unwrap(),
        [ORIGINAL, b"an edit\n"].concat()
    );
    assert_eq!(probes, 1);
}

/// The drive goes silent while the document is open. Nobody has asked it since.
#[test]
fn a_save_elsewhere_does_without_a_drive_that_went_silent_meanwhile() {
    use crate::store::reach::{self, drills};
    for has_copy in [true, false] {
        let root = store::testing::scratch(&format!("went-silent-{has_copy}"));
        let store = Store::open(&root.join("store")).unwrap();
        let source = root.join("far.pdf");
        std::fs::write(&source, b"%PDF-1.4\n").unwrap();
        let mut directory = DocumentDirectory::create(
            &store,
            Name::File("far.pdf"),
            None,
            Init::Destination(&source),
        )
        .unwrap();
        if has_copy {
            directory
                .mutate(None, Mutation::new(Change::Append(b"an edit\n")))
                .unwrap();
        }
        let source = PathBuf::from(directory.snapshot().destination.clone().unwrap());
        let (edits, _) =
            PilotEdit::recover(source.clone(), &store, directory, "tab", |_| None).unwrap();
        assert!(!edits.is_away());

        let drive = drills::Dead::new(&source);
        let near = root.join("near.pdf");
        let saved = save_as_it_is(&edits, Some(&near));
        assert!(reach::is_known_silent(&source));
        if has_copy {
            assert_eq!(saved, Ok(()));
            assert_eq!(std::fs::read(&near).unwrap(), b"%PDF-1.4\nan edit\n");
        } else {
            // Only the drive has the bytes. The refusal comes at once and writes nothing.
            assert_eq!(saved.unwrap_err(), "drive-silent");
            assert!(!near.exists());
        }
        drive.answer();
        drills::next_start(&source);
        drop(edits);
        std::fs::remove_dir_all(root).unwrap();
    }
}

/// A Save of `edits` that adds nothing to the working copy.
fn save_as_it_is(edits: &PilotEdit, save_as: Option<&Path>) -> Result<(), String> {
    let mut history = edits.history.clone();
    let pending = Arc::make_mut(&mut history).begin_save(None);
    let during = DuringSave::new(edits.clone());
    let mut slot = edits.document.directory.lock().unwrap();
    let (_, result, _) = publish(
        slot.as_mut().unwrap(),
        None,
        (&edits.document, &history),
        save_as,
        Expected::Any,
        &[],
        (&[], &mut Vec::new()),
        &[],
        &serde_json::Map::new(),
        (&pending, &during),
        &[],
        false,
        false,
    );
    result.map(drop).map_err(|error| error.code)
}

/// The start gave up a recovery that waited for a drive, and opened the same work without it. When the
/// first one goes on, it finds what the running app has made of that work since.
#[test]
fn a_recovery_that_goes_on_late_leaves_the_work_the_app_uses_now() {
    use crate::store::reach::{self, drills};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn files(dir: &Path, found: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files(&path, found);
            } else {
                let bytes = std::fs::read(&path).unwrap();
                found.insert(path, bytes);
            }
        }
    }

    for case in ["open", "saved elsewhere", "closed"] {
        let root = store::testing::scratch("late-recovery");
        let store = Store::open(&root.join("store")).unwrap();
        let source = root.join("far.pdf");
        std::fs::write(&source, b"%PDF-1.4\n").unwrap();
        let mut directory = DocumentDirectory::create(
            &store,
            Name::File("far.pdf"),
            None,
            Init::Destination(&source),
        )
        .unwrap();
        directory
            .mutate(None, Mutation::new(Change::Append(b"an edit\n")))
            .unwrap();
        let id = directory.id().to_owned();
        // As the store spells it: Windows can have a short name for a folder on the way.
        let source = PathBuf::from(directory.snapshot().destination.clone().unwrap());
        let home = directory.path("");
        drop(directory);

        let drive = drills::Dead::in_reads(&source);
        let ended = Arc::new(AtomicUsize::new(0));
        let (edits, _) = {
            let (id, source, ended) = (id.clone(), source.clone(), ended.clone());
            store
                .on_drive(&id.clone(), move |store| {
                    let found = DocumentDirectory::open(store, &id)
                        .map_err(|error| Unrecovered::from(error.to_string()))
                        .and_then(|directory| {
                            PilotEdit::recover(source.clone(), store, directory, "tab", |_| None)
                        });
                    ended.fetch_add(1, Ordering::SeqCst);
                    found
                })
                .unwrap()
        };
        assert!(edits.is_away() && edits.dirty());
        assert_eq!(ended.load(Ordering::SeqCst), 1);
        if case != "open" {
            assert_eq!(save_as_it_is(&edits, Some(&root.join("near.pdf"))), Ok(()));
        }
        let mut kept = None;
        if case == "closed" {
            let directory = edits.document.directory.lock().unwrap().take().unwrap();
            directory.clean_up().unwrap();
            assert!(!home.exists());
        } else {
            // A step the app is in the middle of: a longer working copy and a new revision, which no
            // manifest names yet. A start removes both.
            let shown = {
                let directory = edits.document.directory.lock().unwrap();
                directory.as_ref().unwrap().lease_current().unwrap()
            };
            let mut current = std::fs::OpenOptions::new()
                .append(true)
                .open(&shown.path)
                .unwrap();
            std::io::Write::write_all(&mut current, b"the next edit\n").unwrap();
            std::fs::write(home.join("r9.pdf"), b"%PDF-1.4\nthe next revision\n").unwrap();
            kept = Some(shown);
        }
        let mut before = BTreeMap::new();
        files(&root, &mut before);

        drive.answer();
        let since = std::time::Instant::now();
        while !reach::ask_again(std::slice::from_ref(&source)) {
            assert!(since.elapsed() < Duration::from_secs(30), "{case}");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(ended.load(Ordering::SeqCst), 2, "{case}");
        let mut after = BTreeMap::new();
        files(&root, &mut after);
        assert!(before == after, "{case}: {:?}", after.keys());
        drills::next_start(&source);
        drop(kept);
        drop(edits);
        std::fs::remove_dir_all(root).unwrap();
    }
}

/// A step of the start still waits in the drive with the lock of the file. What it asked for can happen at
/// any moment, so nothing may be written to that name until it has ended.
#[test]
fn a_save_is_refused_while_an_earlier_step_waits_in_the_drive_of_its_file() {
    use crate::store::{
        lease,
        reach::{self, drills},
    };
    let root = store::testing::scratch("left-lock");
    let store = Store::open(&root.join("store")).unwrap();
    let folder = root.join("drive");
    std::fs::create_dir(&folder).unwrap();
    let source = folder.join("far.pdf");
    std::fs::write(&source, b"%PDF-1.4\n").unwrap();
    let near = root.join("near.pdf");
    std::fs::write(&near, b"%PDF-1.4\n").unwrap();
    let mut directory = DocumentDirectory::create(
        &store,
        Name::File("near.pdf"),
        None,
        Init::Destination(&near),
    )
    .unwrap();
    directory
        .mutate(None, Mutation::new(Change::Append(b"an edit\n")))
        .unwrap();
    let (edits, _) = PilotEdit::recover(near.clone(), &store, directory, "tab", |_| None).unwrap();

    let drive = drills::Dead::in_copies(&source);
    let asked = source.clone();
    let found = reach::work(std::slice::from_ref(&source), move || {
        let _lock = lease::lock_destination(&asked).unwrap();
        drills::copy(&asked);
    });
    assert!(found.is_none());
    #[cfg(unix)]
    std::os::unix::fs::symlink(&folder, root.join("other-name")).unwrap();
    let mut spellings = vec![source.clone(), root.join("other-name").join("far.pdf")];
    // Making a link needs a right on Windows that not every user has.
    spellings.truncate(if cfg!(unix) { 2 } else { 1 });
    for name in &spellings {
        let refused = save_as_it_is(&edits, Some(name));
        assert_eq!(refused.unwrap_err(), "drive-silent", "{name:?}");
        // Whoever comes without asking first is refused by the lock, and does not wait for it.
        assert!(lease::lock_destination(name).is_err());
    }
    assert_eq!(std::fs::read(&source).unwrap(), b"%PDF-1.4\n");
    // Any other file can be saved.
    assert_eq!(save_as_it_is(&edits, None), Ok(()));

    drive.answer();
    let since = std::time::Instant::now();
    while lease::is_left_locked(&source) || !reach::ask_again(std::slice::from_ref(&source)) {
        assert!(since.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(save_as_it_is(&edits, Some(&source)), Ok(()));
    assert_eq!(std::fs::read(&source).unwrap(), b"%PDF-1.4\nan edit\n");
    drills::next_start(&source);
    drop(edits);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_removal_whose_name_another_annotation_shares_is_found_by_its_object() {
    let find = |entries: serde_json::Value, pdf_ref: Option<&str>| {
        let removal = Removal {
            bound_kind: None,
            identity: Identity {
                name: "shared".into(),
                page_index: 2,
            },
            pdf_ref: pdf_ref.map(str::to_owned),
        };
        let chunk = serde_json::json!({ "entries": entries }).to_string();
        match_removals([Ok(chunk)].into_iter(), &[removal])
            .map(|targets| {
                targets
                    .iter()
                    .map(|target| target.object_number)
                    .collect::<Vec<_>>()
            })
            .map_err(|error| error.message)
    };
    let entry = |name: &str, page: u32, object: u32| {
        serde_json::json!({
            "name": name, "pageIndex": page, "objectNumber": object, "generationNumber": 0, "subtype": "Text",
        })
    };
    let twins = serde_json::json!([
        entry("shared", 2, 7),
        entry("shared", 2, 8),
        entry("other", 2, 9),
    ]);
    assert_eq!(find(twins.clone(), Some("7 0 R")), Ok(vec![7]));
    assert_eq!(find(twins.clone(), Some("8 0 R")), Ok(vec![8]));
    // Nothing says which of the two is meant.
    for unknown in [None, Some("9 0 R"), Some("10 0 R")] {
        assert_eq!(
            find(twins.clone(), unknown),
            Err("Ambiguous saved annotation".to_owned())
        );
    }
    // A name on another page is no twin, and a name found once needs no object.
    let single = serde_json::json!([entry("shared", 1, 7), entry("shared", 2, 8)]);
    assert_eq!(find(single, Some("7 0 R")), Ok(vec![8]));
}

#[test]
fn a_new_sticky_deleted_before_save_sends_no_removal() {
    let mut edits = PilotEdit::new("unused.pdf".into(), None);
    edits.import(Vec::new(), "1").unwrap();
    let mut draft = NoteDraft::sticky(0, page(), [40., 40.], "#ffcc00").unwrap();
    draft.text = "temporary".into();
    let id = draft.id().to_owned();
    edits.accept_sticky(draft).unwrap();
    edits.remove(&id).unwrap();
    assert!(edits.history.pending_plan().expected.is_empty());
}

#[test]
fn a_bound_sticky_deletion_never_falls_back_to_its_history_name() {
    let mut note = entity(Kind::Note, 1, None, json!({}));
    note.identity.id = "N".into();
    note.identity.pdf_ref = Some("8 2 R".into());
    let removal = Removal::of(note);
    let find = |page: u32, generation: u16, subtype: &str| {
        let chunk = json!({"entries": [
            {"name":"N", "pageIndex":1, "objectNumber":5, "generationNumber":0, "subtype":"Text"},
            {"name":"N-1", "pageIndex":page, "objectNumber":8, "generationNumber":generation, "subtype":subtype}
        ]});
        match_removals(
            [Ok(chunk.to_string())].into_iter(),
            std::slice::from_ref(&removal),
        )
    };
    for subtype in ["Text", "FreeText", "Unknown"] {
        assert_eq!(
            find(1, 2, subtype).unwrap(),
            [Target {
                page_index: 1,
                object_number: 8,
                generation_number: 2
            }]
        );
    }
    for result in [find(0, 2, "Text"), find(1, 0, "Text"), find(1, 2, "Square")] {
        assert_eq!(result.unwrap_err().code, "revision");
    }
}

#[test]
fn deleting_note_with_locked_reply_refuses_whole_batch() {
    let mut edit = PilotEdit::new(PathBuf::from("/tmp/locked-reply.pdf"), None);
    let unlocked = kinds::from_parse(&json!({
        "kind": "note",
        "pageIndex": 0,
        "objectNumber": 10,
        "generationNumber": 0,
        "name": "note-unlocked",
        "contents": "Unlocked note",
        "author": "Reader",
        "createdAt": null,
        "modifiedAt": null,
        "position": { "left": 0.1, "top": 0.1, "width": 0.05, "height": 0.05 },
        "color": "#f59e0b",
        "open": false,
        "replies": []
    }))
    .unwrap();
    let with_locked_reply = kinds::from_parse(&json!({
        "kind": "note",
        "pageIndex": 0,
        "objectNumber": 11,
        "generationNumber": 0,
        "name": "note-locked-reply",
        "contents": "Parent note",
        "author": "Reader",
        "createdAt": null,
        "modifiedAt": null,
        "position": { "left": 0.2, "top": 0.2, "width": 0.05, "height": 0.05 },
        "color": "#f59e0b",
        "open": false,
        "replies": [{
            "objectNumber": 12,
            "generationNumber": 0,
            "contents": "Locked reviewer reply",
            "author": "Reviewer",
            "createdAt": null,
            "modifiedAt": null
        }]
    }))
    .unwrap();
    let unlocked_id = unlocked.identity.id.clone();
    let parent_id = with_locked_reply.identity.id.clone();
    edit.import(vec![unlocked, with_locked_reply], "rev-1")
        .unwrap();
    edit.set_locked_reply_refs(std::collections::BTreeSet::from(["11 0 R".to_owned()]));

    let batch_err = edit
        .change_selection([
            (unlocked_id.as_str(), AnnotationEdit::Delete),
            (parent_id.as_str(), AnnotationEdit::Delete),
        ])
        .expect_err("deleting a batch containing a locked reply must fail");
    assert_eq!(batch_err.code, "read-only");
    assert_eq!(
        batch_err.user_reason,
        Some(crate::engine::UserReason::LockedReply)
    );
    assert!(
        edit.get(&unlocked_id).is_some(),
        "unlocked sibling must not be partially deleted"
    );
    assert!(edit.get(&parent_id).is_some(), "parent note must remain");
    let remove_err = edit
        .remove(&parent_id)
        .expect_err("Assistant remove must also refuse deleting a note with a locked reply");
    assert_eq!(
        remove_err.user_reason,
        Some(crate::engine::UserReason::LockedReply)
    );
    assert!(edit.get(&parent_id).is_some());

    // Editing the unlocked parent note itself must still work.
    let mut patch = serde_json::Map::new();
    patch.insert("contents".into(), json!("Updated parent note"));
    edit.update(&parent_id, patch)
        .expect("editing unlocked parent note with a locked reply remains allowed");

    // A partial read also protects unrelated file annotations. Both reasons survive Undo.
    edit.set_inventory(AnnotationInventory::interrupted(
        1,
        InventoryOmission::UnreadablePages,
    ));
    assert_eq!(
        edit.change_selection([(unlocked_id.as_str(), AnnotationEdit::Delete)])
            .unwrap_err()
            .user_reason,
        Some(crate::engine::UserReason::IncompleteThread)
    );
    // Undo after a page operation restores locked-reply knowledge on the previous side.
    edit.apply_pages_for_test(crate::history::pages::PageMap::identity(1), Vec::new());
    assert!(edit.get(&parent_id).is_none());
    // The synthetic checkpoint has no files on disk. Undo its in-memory history.
    assert!(Arc::make_mut(&mut edit.history).undo());
    assert_eq!(
        edit.remove(&unlocked_id).unwrap_err().user_reason,
        Some(crate::engine::UserReason::IncompleteThread)
    );
    assert!(
        edit.has_locked_reply_id(&parent_id),
        "undoing a page operation must restore locked-reply refs for the restored side"
    );
    assert_eq!(
        edit.remove(&parent_id).unwrap_err().user_reason,
        Some(crate::engine::UserReason::LockedReply)
    );
}

#[test]
fn edits_differing_only_in_zero_width_space_or_bom_are_kept_and_imported_ones_stay_clean() {
    let mut edit = PilotEdit::new("source.pdf".into(), None);
    let mut imported = entity(
        Kind::Note,
        0,
        None,
        json!({
            "contents": "legacy\u{200B}note\u{FEFF}\u{200B}",
            "position": {"left": 0.2, "top": 0.3, "width": 0.04, "height": 0.04},
            "color": "#f59e0b",
            "open": false
        }),
    );
    imported.identity.pdf_ref = Some("5 0 R".into());
    imported.materialized = true;
    let imported_id = imported.identity.id.clone();
    edit.import(vec![imported], "rev-1").unwrap();
    assert!(
        !edit.dirty(),
        "opening an existing file whose note ends with U+200B or contains U+FEFF must not mark it changed"
    );

    // Editing a note by only inserting U+200B or inner U+FEFF must not be dropped.
    let mut sticky = NoteDraft::sticky(0, page(), [120., 60.], "#f59e0b").unwrap();
    sticky.text = "ab".into();
    let sticky_id = sticky.base.identity.id.clone();
    edit.accept_sticky(sticky).unwrap();
    for next in ["a\u{200B}b", "a\u{200B}b\u{200B}", "a\u{FEFF}b"] {
        let mut draft = NoteDraft::editing(edit.get(&sticky_id).unwrap()).unwrap();
        draft.text = next.into();
        edit.accept_sticky(draft).unwrap();
        assert_eq!(edit.get(&sticky_id).unwrap().fields["contents"], next);
    }
    assert!(edit.undo());
    assert_eq!(
        edit.get(&sticky_id).unwrap().fields["contents"],
        "a\u{200B}b\u{200B}"
    );
    assert!(edit.undo());
    assert_eq!(
        edit.get(&sticky_id).unwrap().fields["contents"],
        "a\u{200B}b"
    );

    // Removing a trailing U+200B from an imported note marks the document dirty.
    let mut patch = serde_json::Map::new();
    patch.insert("contents".into(), json!("legacy\u{200B}note\u{FEFF}"));
    edit.update(&imported_id, patch).unwrap();
    assert!(edit.dirty());
    assert_eq!(
        edit.get(&imported_id).unwrap().fields["contents"],
        "legacy\u{200B}note\u{FEFF}"
    );
}

#[test]
fn viewed_picture_first_note_recovers_and_undo_returns_to_the_picture() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(&root.path().join("store")).unwrap();
    let image = root.path().join("scan.png");
    let pdf = root.path().join("converted.pdf");
    let bytes = crate::whiteboard::build_blank_pdf(1);
    std::fs::write(&image, b"original").unwrap();
    std::fs::write(&pdf, &bytes).unwrap();
    let mut edits = PilotEdit::viewed_picture(&store, &image, &pdf).unwrap();
    let id = edits.directory_id().unwrap();
    let revision = crate::engine::file_revision(&edits.working().unwrap().path).unwrap();
    edits.import(vec![], &revision).unwrap();
    assert!(!edits.dirty());
    let mut note = NoteDraft::sticky(0, page(), [80., 80.], "#f59e0b").unwrap();
    note.text = "First change".into();
    let key = note.base.identity.id.clone();
    edits.accept_sticky(note).unwrap();
    assert!(edits.dirty() && edits.needs_save_as());
    assert!(edits.undo());
    assert!(!edits.dirty());
    assert!(edits.redo());
    let permit = Arc::new(());
    edits
        .clone()
        .store_drafts(&revision, &Default::default(), &Arc::downgrade(&permit))
        .unwrap();
    drop(edits);
    let moved = root.path().join("moved.pdf");
    std::fs::rename(&image, &moved).unwrap();
    std::fs::write(&image, b"replacement").unwrap();
    let directory = DocumentDirectory::open(&store, &id).unwrap();
    let (mut back, _) = PilotEdit::recover(
        root.path().join("scan.pdf"),
        &store,
        directory,
        "tab",
        |_| Some(page()),
    )
    .unwrap();
    back.import(vec![], &revision).unwrap();
    assert_eq!(back.get(&key).unwrap().fields["contents"], "First change");
    assert!(back.dirty() && back.needs_save_as());
    let original = back.projection().picture.unwrap();
    assert_eq!(original.path, image);
    let fact = crate::store::witness::path_fact(&moved).unwrap();
    assert!(original.matches(&moved, fact.as_deref()));
    assert_eq!(
        back.save(None, &revision, &[page()]).err().unwrap().code,
        "save-as"
    );
    assert_eq!(std::fs::read(&image).unwrap(), b"replacement");
    std::fs::remove_file(&image).unwrap();
    assert_eq!(
        std::fs::read(back.working().unwrap().path.clone()).unwrap(),
        bytes
    );
    assert!(back.save(Some(&image), &revision, &[page()]).is_err());
    assert!(!image.exists());
}

#[test]
fn viewed_picture_save_as_refuses_alias_without_signed_wording() {
    use crate::store::directory::SaveOptions;
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(&root.path().join("store")).unwrap();
    let image = root.path().join("scan.png");
    let alias = root.path().join("alias.pdf");
    let pdf = root.path().join("converted.pdf");
    std::fs::write(&image, b"original").unwrap();
    std::fs::hard_link(&image, &alias).unwrap();
    std::fs::write(&pdf, crate::whiteboard::build_blank_pdf(1)).unwrap();
    let edits = PilotEdit::viewed_picture(&store, &image, &pdf).unwrap();
    let id = edits.directory_id().unwrap();
    drop(edits);
    let mut dir = DocumentDirectory::open(&store, &id).unwrap();
    assert!(dir.state().protected_original.is_none());
    let saved = root.path().join("published.pdf");
    dir.save(SaveOptions {
        expected: Some(1),
        save_as: Some(&saved),
        save_as_expected: crate::store::publication::Expected::Missing,
        ..Default::default()
    })
    .unwrap();
    assert!(saved.exists());
    assert!(dir.snapshot().picture().is_some());
    assert!(
        PilotEdit::new(saved, Some(store.clone()))
            .projection()
            .picture
            .is_none()
    );
    for target in [&image, &alias] {
        let error = dir
            .save(SaveOptions {
                expected: Some(1),
                save_as: Some(target),
                ..Default::default()
            })
            .err()
            .unwrap();
        assert!(matches!(
            error,
            StoreError::ReservedTarget(_) | StoreError::NameTaken
        ));
        assert_eq!(std::fs::read(target).unwrap(), b"original");
    }
}

// APFS refuses such a name itself.
#[cfg(target_os = "linux")]
#[test]
fn viewed_picture_rejects_non_utf8_before_manifest_serialization() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let root = tempfile::tempdir().unwrap();
    let store = Store::open(&root.path().join("store")).unwrap();
    let path = root.path().join(OsStr::from_bytes(b"bad\xff.png"));
    // macOS can reject the name at creation. The grant must still reject it before lookup.
    let version = match std::fs::write(&path, b"original") {
        Ok(()) => crate::store::witness::path_fact(&path).unwrap(),
        Err(error) if error.raw_os_error() == Some(libc::EILSEQ) => None,
        Err(error) => panic!("{error}"),
    };
    let original = crate::workspace::document::Original {
        protected_pdf: false,
        version,
        path,
    };
    assert!(serde_json::to_value(&original).is_err());
    let result = PilotEdit::convert_picture(
        &store,
        &original.path,
        &crate::jobs::Stop::default(),
        &mut |_| {},
    );
    assert!(matches!(result, Err(Some(error)) if error.code == "invalid-source"));
}

#[test]
fn viewed_picture_save_as_distinguishes_equal_length_files() {
    use crate::store::{directory::SaveOptions, publication::Expected, witness};
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(&root.path().join("store")).unwrap();
    let source = root.path().join("photo.jpg");
    let target = root.path().join("other.pdf");
    let pdf = root.path().join("converted.pdf");
    let mut bytes = crate::whiteboard::build_blank_pdf(1);
    bytes.resize(bytes.len() + 128, b' ');
    std::fs::write(&source, vec![42; bytes.len()]).unwrap();
    std::fs::copy(&source, &target).unwrap();
    std::fs::write(&pdf, crate::whiteboard::build_blank_pdf(1)).unwrap();
    let edits = PilotEdit::viewed_picture(&store, &source, &pdf).unwrap();
    let id = edits.directory_id().unwrap();
    drop(edits);
    let mut dir = DocumentDirectory::open(&store, &id).unwrap();
    let mut save = || {
        dir.save(SaveOptions {
            expected: Some(1),
            save_as: Some(&target),
            save_as_expected: Expected::Version(witness::approval(&target).unwrap().unwrap()),
            ..Default::default()
        })
    };
    assert!(matches!(save(), Err(StoreError::NameTaken)));
    std::fs::write(&target, &bytes).unwrap();
    std::fs::rename(&source, root.path().join("away")).unwrap();
    assert!(save().unwrap_err().to_string().contains("original picture"));
    std::fs::rename(root.path().join("away"), &source).unwrap();
    assert!(matches!(
        save(),
        Ok(crate::store::directory::SaveResult::Saved { .. })
    ));
    assert_eq!(
        std::fs::read(&target).unwrap(),
        crate::whiteboard::build_blank_pdf(1)
    );
    assert_eq!(std::fs::read(&source).unwrap(), vec![42; bytes.len()]);
}

#[test]
fn comment_thread_reaches_the_writer_only_after_a_saved_deletion() {
    let mut edits = PilotEdit::new("source.pdf".into(), None);
    let mut source: Vec<Value> = serde_json::from_str(include_str!("kinds.parse.json")).unwrap();
    let markup = source.last_mut().unwrap();
    markup["recoveryData"] = json!("deadbeef");
    markup["replies"] = json!([{"contents": "Reply"}, {"contents": "Nested"}]);
    let imported = kinds::from_parse(markup).unwrap();
    let id = imported.identity.id.clone();
    let hint = |entity: &Entity| {
        kinds::payload(std::slice::from_ref(entity), &[], &[page()]).unwrap()["markup"]["hints"][0]
            .clone()
    };
    assert!(hint(&imported).get("recoveryData").is_none());
    edits.import(vec![imported], "1").unwrap();
    edits.remove(&id).unwrap();
    let history = Arc::make_mut(&mut edits.history);
    let save = history.begin_save(None);
    history.settle(save, Settled::Published(&[])).unwrap();
    assert!(edits.undo());
    let restored = edits.get(&id).unwrap();
    assert!(restored.identity.pdf_ref.is_none());
    assert_eq!(restored.fields["replies"], markup["replies"]);
    assert_eq!(hint(restored)["recoveryData"], markup["recoveryData"]);
}

#[test]
fn comment_thread_removal_uses_the_bound_markup_even_when_a_reply_has_its_name() {
    let mut mark = entity(Kind::TextMarkup, 1, None, json!({}));
    mark.identity.id = "N".into();
    mark.identity.pdf_ref = Some("8 2 R".into());
    let chunk = json!({"entries":[
        {"name":"N", "pageIndex":1, "objectNumber":5, "generationNumber":0, "subtype":"Text"},
        {"name":"N-1", "pageIndex":1, "objectNumber":8, "generationNumber":2, "subtype":"Highlight"}
    ]});
    let targets =
        match_removals([Ok(chunk.to_string())].into_iter(), &[Removal::of(mark)]).unwrap();
    assert_eq!(
        targets,
        [Target {
            page_index: 1,
            object_number: 8,
            generation_number: 2
        }]
    );
}

#[test]
fn comment_thread_keeps_its_binding_after_two_reads_without_an_undo_graph() {
    let mut edits = PilotEdit::new("source.pdf".into(), None);
    let source: Vec<Value> = serde_json::from_str(include_str!("kinds.parse.json")).unwrap();
    let mark = |name: &str, object: u32, admitted: bool| {
        let mut entry = source.last().unwrap().clone();
        entry["name"] = json!(name);
        entry["objectNumber"] = json!(object);
        entry["replies"] = json!([{"contents": object.to_string()}]);
        if admitted {
            entry["recoveryData"] = json!("deadbeef");
        }
        kinds::from_parse(&entry).unwrap()
    };
    edits
        .import(vec![mark("N", 19, true), mark("other", 7, true)], "1")
        .unwrap();
    for revision in ["2", "3"] {
        edits
            .import(vec![mark("N", 7, true), mark("N-1", 19, false)], revision)
            .unwrap();
        edits.set_locked_reply_refs(BTreeSet::from(["19 0 R".into()]));
        let restored = edits.get("N").unwrap();
        assert_eq!(restored.identity.pdf_ref.as_deref(), Some("19 0 R"));
        assert!(!restored.fields.contains_key("recoveryData"));
    }
    edits
        .update(
            "N",
            [("contents".into(), "Edited".into())].into_iter().collect(),
        )
        .unwrap();
    assert_eq!(
        edits.get("N").unwrap().identity.pdf_ref.as_deref(),
        Some("19 0 R")
    );
    assert!(edits.remove("N").is_err());
    edits
        .import(vec![mark("N", 7, true), mark("N-1", 19, true)], "4")
        .unwrap();
    edits.set_locked_reply_refs(BTreeSet::new());
    edits.remove("N").unwrap();
    assert_eq!(
        edits.live().next().unwrap().identity.pdf_ref.as_deref(),
        Some("7 0 R")
    );
}

#[test]
fn recovery_opens_full_private_copy_while_online_only_original_is_offline_and_rejects_incomplete_copy()
 {
    let page = || PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };

    // 1. Committed full private copy opens without reading an offline online-only original.
    {
        let root = tempfile::tempdir().unwrap();
        let (source, store, edits) = with_stored_note(root.path(), Copy::Background);
        let id = edits.directory_id().unwrap();
        drop(edits);
        // Simulate an offline placeholder whose metadata exists while opening bytes fails.
        std::fs::write(&source, b"offline placeholder").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o000)).unwrap();
        }
        let _online = crate::application::online::FakeOnline::mark(&source);
        assert!(
            crate::store::reach::silent_with_reads([source.clone()], [source.clone()]).is_empty()
        );
        let directory = DocumentDirectory::open(&store, &id).unwrap();
        assert!(!directory.state().damaged);
        assert!(directory.state().current.is_some());
        let (recovered, _, _) =
            PilotEdit::recover_reading(source.clone(), &store, directory, "tab", |input| {
                assert_ne!(input, source);
                assert!(input.starts_with(store.root()));
                move |i| (i < 2).then(page)
            })
            .expect("full private copy must open while online-only original is offline");
        assert!(recovered.dirty());
        assert_eq!(recovered.live().count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o644));
        }
    }

    // 2. Complete vs incomplete interrupted takeover copy while online-only original is offline.
    for complete in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let (source, store, edits) = with_stored_note(root.path(), Copy::Absent);
        let id = edits.directory_id().unwrap();
        drop(edits);
        let bytes = std::fs::read(&source).unwrap();
        let content = crate::store::witness::content_of_path(&source, bytes.len() as u64).unwrap();
        let doc_dir = store.root().join("documents").join(&id);
        let written = if complete {
            &bytes[..]
        } else {
            &bytes[..bytes.len() - 1]
        };
        std::fs::write(doc_dir.join("r1.pdf"), written).unwrap();
        let manifest_path = doc_dir.join("manifest.json");
        let mut record: serde_json::Map<String, Value> =
            serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
        record.insert(
            "evbTaking".into(),
            json!({
                "from": source.to_string_lossy(),
                "content": content,
                "opened": true,
            }),
        );
        std::fs::write(&manifest_path, serde_json::to_vec(&record).unwrap()).unwrap();
        std::fs::remove_file(&source).unwrap();
        let _online = crate::application::online::FakeOnline::mark(&source);

        let directory = DocumentDirectory::open(&store, &id).unwrap();
        if complete {
            assert!(
                directory.state().current.is_some(),
                "verified full taken copy must promote when original is online-only"
            );
            let (recovered, _, _) =
                PilotEdit::recover_reading(source.clone(), &store, directory, "tab", |input| {
                    assert_ne!(input, source);
                    assert!(input.starts_with(store.root()));
                    move |i| (i < 2).then(page)
                })
                .expect("verified taken copy must open without touching offline original");
            assert!(recovered.dirty());
            assert_eq!(recovered.live().count(), 1);
        } else {
            assert!(
                directory.state().current.is_none(),
                "incomplete taken copy must never be promoted"
            );
            let result =
                PilotEdit::recover_reading(source.clone(), &store, directory, "tab", |_| {
                    move |i| (i < 2).then(page)
                });
            assert!(
                result.is_err(),
                "incomplete taken copy must never open while original is offline"
            );
        }
    }

    // 3. Truncated committed private copy is marked damaged and never opens.
    {
        let root = tempfile::tempdir().unwrap();
        let (source, store, edits) = with_stored_note(root.path(), Copy::Background);
        let id = edits.directory_id().unwrap();
        drop(edits);
        let copy_path = store.root().join("documents").join(&id).join("r1.pdf");
        let bytes = std::fs::read(&copy_path).unwrap();
        std::fs::write(&copy_path, &bytes[..bytes.len() - 1]).unwrap();
        std::fs::remove_file(&source).unwrap();
        let _online = crate::application::online::FakeOnline::mark(&source);

        let directory = DocumentDirectory::open(&store, &id).unwrap();
        assert!(directory.state().damaged);
        assert!(directory.state().current.is_none());
    }

    // 4. Interrupted save with matching private copy defers while online-only, verifies on return
    // (both matching and same-length mismatched bytes), and preserves discard refusal without reoffer.
    for (bytes_match, discard_while_online) in [(true, false), (false, false), (true, true)] {
        let root = tempfile::tempdir().unwrap();
        let (source, store, edits) = with_stored_note(root.path(), Copy::Background);
        let id = edits.directory_id().unwrap();
        drop(edits);
        let doc_dir = store.root().join("documents").join(&id);
        let mut disk_bytes = std::fs::read(doc_dir.join("r1.pdf")).unwrap();
        if !bytes_match {
            let last = disk_bytes.last_mut().unwrap();
            *last ^= 0xff;
        }
        // Same-length file at destination: would settle or fail verification immediately if read.
        std::fs::write(&source, &disk_bytes).unwrap();
        let published_witness = crate::store::witness::path_fact(&source).unwrap().unwrap();
        let manifest_path = doc_dir.join("manifest.json");
        let mut record: serde_json::Map<String, Value> =
            serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
        record.insert("baseline".into(), json!("size:1:mtime:1"));
        record["current"]["witness"] = json!(published_witness);
        record.insert(
            "pendingPublish".into(),
            json!({
                "destination": source.to_string_lossy(),
                "witness": published_witness,
            }),
        );
        std::fs::write(&manifest_path, serde_json::to_vec(&record).unwrap()).unwrap();

        let online = crate::application::online::FakeOnline::mark(&source);
        let directory = DocumentDirectory::open(&store, &id).unwrap();
        assert!(
            directory.snapshot().pending_publish.is_some(),
            "pending publish must stay deferred while destination is online-only"
        );
        assert_eq!(
            directory.snapshot().baseline.as_deref(),
            Some("size:1:mtime:1")
        );
        assert!(directory.snapshot().current.is_some());
        assert!(directory.snapshot().needs_publication());
        if discard_while_online {
            assert!(
                directory.remove().is_err(),
                "unsettled online-only directory must not be deleted on remove"
            );
            let reopened = DocumentDirectory::open(&store, &id).unwrap();
            assert!(reopened.snapshot().pending_publish.is_some());
            assert!(reopened.snapshot().is_discarded());
            drop(reopened);
            drop(online);
            let settled = DocumentDirectory::open(&store, &id).unwrap();
            assert!(settled.snapshot().pending_publish.is_none());
            assert!(settled.snapshot().is_discarded());
            continue;
        }
        let (recovered, _, _) =
            PilotEdit::recover_reading(source.clone(), &store, directory, "tab", |input| {
                assert_ne!(input, source);
                assert!(input.starts_with(store.root()));
                move |i| (i < 2).then(page)
            })
            .expect("private copy must open while interrupted save is deferred");
        assert!(recovered.dirty());
        drop(recovered);

        // Once the destination is local again, ordinary verification settles the pending save.
        drop(online);
        let settled = DocumentDirectory::open(&store, &id).unwrap();
        assert!(
            settled.snapshot().pending_publish.is_none(),
            "pending publish must settle once destination is local again"
        );
        assert_eq!(settled.snapshot().needs_publication(), !bytes_match);
        assert_eq!(
            settled.snapshot().baseline.as_deref() == Some("size:1:mtime:1"),
            !bytes_match
        );
    }
}
