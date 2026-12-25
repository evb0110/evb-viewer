    fn minimal_jpeg_bytes() -> Vec<u8> {
        vec![
            0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 0x08, 0x00, 0x01, 0x00, 0x01, 0x03, 0x01,
            0x11, 0x00, 0x02, 0x11, 0x00, 0x03, 0x11, 0x00, 0xFF, 0xD9,
        ]
    }

    thread_local! {
        static PLACED_IMAGE_TEMP_FILES: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    struct PlacedImageTestCleanup;

    impl Drop for PlacedImageTestCleanup {
        fn drop(&mut self) {
            let paths = PLACED_IMAGE_TEMP_FILES.with(|files| std::mem::take(&mut *files.borrow_mut()));
            for path in paths {
                let _ = remove_file(path);
            }
        }
    }

    struct PlacedImageContinuationCleanup {
        pdf_path: PathBuf,
    }

    impl Drop for PlacedImageContinuationCleanup {
        fn drop(&mut self) {
            let _ = remove_file(&self.pdf_path);
        }
    }

    fn placed_jpeg_mutation() -> PlacedImage {
        let bytes_path = temp_pdf_path("placed-image-jpeg");
        let bytes = minimal_jpeg_bytes();
        write(&bytes_path, &bytes).unwrap();
        PLACED_IMAGE_TEMP_FILES.with(|files| files.borrow_mut().push(bytes_path.clone()));
        PlacedImage {
            author: None,
            bytes_base64: None,
            bytes_source_index: None,
            page_index: 0,
            stable_key: None,
            annotation_id: None,
            x: 0.1,
            y: 0.25,
            width: 0.3,
            height: 0.2,
            rotation_degrees: Some(15.0),
            mime_type: "image/jpeg".to_string(),
            bytes_path,
            byte_length: bytes.len() as u64,
            sha256: sha256_hex(&bytes),
            validated_bytes: std::cell::RefCell::new(None),
        }
    }

    #[test]
    fn rejects_placed_image_sidecars_whose_manifest_no_longer_matches() {
        let _sidecar_cleanup = PlacedImageTestCleanup;
        let mut image = placed_jpeg_mutation();
        image.sha256 = "0".repeat(64);
        let error = validate_placed_images(&[image]).unwrap_err();
        let native_error = error.downcast_ref::<NativeError>().unwrap();
        assert_eq!(native_error.code, NativeErrorCode::InvalidRequest);
    }

    #[test]
    fn placed_image_metadata_limits_reject_before_opening_payloads() {
        let _sidecar_cleanup = PlacedImageTestCleanup;
        use std::cell::Cell;
        use std::fs::File;

        let mut image = placed_jpeg_mutation();
        File::options()
            .write(true)
            .open(&image.bytes_path)
            .unwrap()
            .set_len(5)
            .unwrap();
        image.byte_length = 4;
        let open_count = Cell::new(0usize);
        let error = validate_placed_image_payloads_with_limits_and_open(
            &[image],
            4,
            8,
            |path| {
                open_count.set(open_count.get() + 1);
                File::open(path)
            },
        )
        .unwrap_err();

        assert_eq!(
            error.downcast_ref::<NativeError>().unwrap().code,
            NativeErrorCode::TooLarge
        );
        assert_eq!(open_count.get(), 0);
    }

    #[test]
    fn placed_image_aggregate_limit_is_checked_before_any_payload_read() {
        let _sidecar_cleanup = PlacedImageTestCleanup;
        use std::cell::Cell;
        use std::fs::File;

        let mut images = [placed_jpeg_mutation(), placed_jpeg_mutation()];
        for image in &mut images {
            write(&image.bytes_path, b"ab").unwrap();
            image.byte_length = 2;
            image.sha256 = sha256_hex(b"ab");
        }
        let open_count = Cell::new(0usize);
        let error = validate_placed_image_payloads_with_limits_and_open(
            &images,
            4,
            3,
            |path| {
                open_count.set(open_count.get() + 1);
                File::open(path)
            },
        )
        .unwrap_err();

        let native_error = error.downcast_ref::<NativeError>().unwrap();
        assert_eq!(native_error.code, NativeErrorCode::TooLarge);
        assert!(native_error.message.contains("3-byte aggregate admission ceiling"));
        assert_eq!(open_count.get(), 0);
    }

    #[test]
    fn placed_image_apply_reuses_validated_bytes_after_sidecar_removal() {
        let _sidecar_cleanup = PlacedImageTestCleanup;
        let (mut document, page_id) = create_test_document();
        let image = placed_jpeg_mutation();
        let image_path = image.bytes_path.clone();
        let mutations = NativeMutationsFile {
            placed_images: vec![image],
            ..NativeMutationsFile::default()
        };
        validate_placed_images(&mutations.placed_images).unwrap();
        remove_file(&image_path).unwrap();

        apply_native_mutations(&mut document, &mutations, "D:20260609123456Z").unwrap();

        assert_eq!(get_page_annots(&document, page_id).unwrap().len(), 1);
    }

    #[test]
    fn patches_an_existing_stamp_without_dropping_foreign_keys() {
        let (mut document, page_id) = create_test_document();
        let first = placed_jpeg_mutation();
        let first_path = first.bytes_path.clone();
        let mut first = first;
        first.stable_key = Some("stamp-preserve".to_string());
        let first_bytes = read(&first_path).unwrap();
        apply_placed_images(
            &mut document,
            std::slice::from_ref(&first),
            vec![first_bytes],
            0,
            "D:20260831130000Z",
            &mut None,
        )
        .unwrap();
        let stamp_ref = get_page_annots(&document, page_id).unwrap()[0]
            .as_reference()
            .unwrap();
        let stamp = document.get_dictionary_mut(stamp_ref).unwrap();
        stamp.set(
            "NM",
            Object::string_literal("placed-image-native:stamp-preserve"),
        );
        stamp.set("RC", Object::string_literal("<p>rich stamp</p>"));
        stamp.set("State", Object::Name(b"Accepted".to_vec()));
        stamp.set("IRT", Object::Reference((900, 0)));
        stamp.set("UnknownKey", Object::Integer(77));
        let before = stamp.clone();

        let updated = placed_jpeg_mutation();
        let updated_path = updated.bytes_path.clone();
        let mut updated = updated;
        updated.stable_key = Some("stamp-preserve".to_string());
        updated.annotation_id = Some(format!("{} {} R", stamp_ref.0, stamp_ref.1));
        updated.x = 0.5;
        let updated_bytes = read(&updated_path).unwrap();
        apply_placed_images(
            &mut document,
            std::slice::from_ref(&updated),
            vec![updated_bytes],
            0,
            "D:20260831130100Z",
            &mut None,
        )
        .unwrap();

        let after = document.get_dictionary(stamp_ref).unwrap();
        assert_unowned_keys_unchanged(
            &before,
            after,
            &[b"Rect", b"AP", b"F", b"NM", b"M"],
        )
        .unwrap();
        assert_eq!(
            read_annotation_name(after).as_deref(),
            Some("placed-image-native:stamp-preserve")
        );
        let _ = remove_file(first_path);
        let _ = remove_file(updated_path);
    }

    #[test]
    fn deleting_a_foreign_stamp_keeps_a_shared_placed_image_appearance() {
        let (mut document, page_id) = create_test_document();
        let managed = placed_jpeg_mutation();
        let managed_path = managed.bytes_path.clone();
        let managed_bytes = read(&managed_path).unwrap();
        apply_placed_images(
            &mut document,
            std::slice::from_ref(&managed),
            vec![managed_bytes],
            0,
            "D:20260831130000Z",
            &mut None,
        )
        .unwrap();
        let managed_ref = get_page_annots(&document, page_id).unwrap()[0]
            .as_reference()
            .unwrap();
        let (appearance_ref, image_ref) = placed_image_appearance_refs(&document, managed_ref)
            .expect("managed stamp appearance graph");

        let foreign_ref = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Stamp",
            "Rect" => vec![30.into(), 30.into(), 60.into(), 60.into()],
            "NM" => Object::string_literal("foreign-stamp"),
            "AP" => dictionary! { "N" => Object::Reference(appearance_ref) },
        });
        let mut annots = get_page_annots(&document, page_id).unwrap();
        annots.push(Object::Reference(foreign_ref));
        document
            .get_dictionary_mut(page_id)
            .unwrap()
            .set("Annots", Object::Array(annots));

        delete_annotations(
            &mut document,
            &[AnnotationDelete {
                page_index: 0,
                object_number: Some(foreign_ref.0),
                generation_number: Some(foreign_ref.1),
                stable_key: None,
                created_at: None,
            }],
        )
        .unwrap();

        assert_eq!(
            get_page_annots(&document, page_id).unwrap(),
            vec![Object::Reference(managed_ref)]
        );
        assert!(document.get_dictionary(managed_ref).is_ok());
        assert!(document.get_object(appearance_ref).is_ok());
        assert!(document.get_object(image_ref).is_ok());
        assert!(document.get_object(foreign_ref).is_err());
        let _ = remove_file(managed_path);
    }

    #[test]
    fn rejects_duplicate_stable_placed_image_targets_without_an_exact_ref() {
        let _sidecar_cleanup = PlacedImageTestCleanup;
        let (mut document, page_id) = create_test_document();
        let stable_key = "placed-image-duplicate";
        let stamp_ids = (0..2)
            .map(|_| {
                document.add_object(dictionary! {
                    "Type" => "Annot",
                    "Subtype" => "Stamp",
                    "Rect" => vec![10.into(), 10.into(), 20.into(), 20.into()],
                    "NM" => Object::string_literal(stable_key),
                })
            })
            .collect::<Vec<_>>();
        document
            .get_dictionary_mut(page_id)
            .unwrap()
            .set("Annots", stamp_ids.iter().copied().map(Object::Reference).collect::<Vec<_>>());
        let mut image = placed_jpeg_mutation();
        image.stable_key = Some(stable_key.to_string());

        let error = apply_native_mutations(
            &mut document,
            &NativeMutationsFile {
                placed_images: vec![image],
                ..NativeMutationsFile::default()
            },
            "D:20260829120500+04'00'",
        )
        .expect_err("duplicate stable Stamp identity must fail closed");

        assert!(error.to_string().contains("more than one Stamp"));
    }

    #[test]
    fn appends_placed_jpeg_as_incremental_stamp_annotation() {
        let _sidecar_cleanup = PlacedImageTestCleanup;
        let (mut document, page_id) = create_test_document();
        let input_path = temp_pdf_path("append-placed-image-input");
        let output_path = temp_pdf_path("append-placed-image-output");
        let mut original_bytes = Vec::new();
        document.save_to(&mut original_bytes).unwrap();
        write(&input_path, &original_bytes).unwrap();
        write(&output_path, &original_bytes).unwrap();
        let placed_image = placed_jpeg_mutation();
        let modified_at = "D:20260609123456+03'00'";
        let mutations = NativeMutationsFile {
            updates: Vec::new(),
            geometry_updates: Vec::new(),
            notes: Vec::new(),
            free_text_notes: Vec::new(),
            text_boxes: Vec::new(),
            deletes: Vec::new(),
            page_rotations: Vec::new(),
            ocr_correction: None,
            page_crops: Vec::new(),
            page_crop_removals: Vec::new(),
            page_labels: None,
            bookmarks: None,
            opening_page: None,
            shapes: None,
            markup: None,
            placed_images: vec![placed_image],
            placed_image_geometry_updates: Vec::new(),
            continuation: None,
        };
        append_native_mutations(
            &input_path,
            &output_path,
            &mutations,
            modified_at,
        )
        .unwrap();

        let output_bytes = read(&output_path).unwrap();
        assert!(output_bytes.starts_with(&original_bytes));
        assert!(output_bytes.len() > original_bytes.len());
        assert!(output_bytes
            .windows(b"/Prev".len())
            .any(|window| window == b"/Prev"));

        let loaded = Document::load(&output_path).unwrap();
        let annots = get_page_annots(&loaded, page_id).unwrap();
        assert_eq!(annots.len(), 1);
        let stamp_id = annots[0].as_reference().unwrap();
        let stamp = loaded.get_dictionary(stamp_id).unwrap();
        assert_eq!(annotation_subtype(stamp), "stamp");
        assert_eq!(
            stamp.get(b"NM").ok().and_then(pdf_string_to_text).as_deref(),
            Some("0:0:D:20260609123456+03'00'")
        );
        assert_eq!(
            stamp.get(b"M").ok().and_then(pdf_string_to_text).as_deref(),
            Some(modified_at)
        );

        let expected = placed_image_geometry(
            &placed_jpeg_mutation(),
            resolve_page_view(&loaded, page_id).unwrap(),
            resolve_page_rotation(&loaded, page_id).unwrap(),
        )
        .unwrap();
        validate_rect_approximately(
            parse_rect(stamp.get(b"Rect").unwrap()).unwrap(),
            expected.rect,
            "placed image test rect",
        )
        .unwrap();

        let ap = stamp.get(b"AP").unwrap().as_dict().unwrap();
        let normal_ref = ap.get(b"N").unwrap().as_reference().unwrap();
        assert!(matches!(
            loaded.get_object(normal_ref).unwrap(),
            Object::Stream(_)
        ));

        let _ = remove_file(input_path);
        let _ = remove_file(output_path);
    }

    #[test]
    fn keeps_fallback_names_unique_when_placed_images_continue_across_chunks() {
        let _sidecar_cleanup = PlacedImageTestCleanup;
        let (mut document, page_id) = create_test_document();
        let pdf_path = temp_pdf_path("continued-placed-images");
        let mut original_bytes = Vec::new();
        document.save_to(&mut original_bytes).unwrap();
        write(&pdf_path, &original_bytes).unwrap();

        let mut images = (0..17).map(|_| placed_jpeg_mutation()).collect::<Vec<_>>();
        let trailing_images = images.split_off(16);
        let _cleanup = PlacedImageContinuationCleanup {
            pdf_path: pdf_path.clone(),
        };
        let modified_at = "D:20260829121300+04'00'";
        append_native_mutations(
            &pdf_path,
            &pdf_path,
            &NativeMutationsFile {
                placed_images: images,
                ..NativeMutationsFile::default()
            },
            modified_at,
        )
        .unwrap();
        append_native_mutations(
            &pdf_path,
            &pdf_path,
            &NativeMutationsFile {
                placed_images: trailing_images,
                continuation: Some(NativeMutationContinuation {
                    family: NativeMutationContinuationFamily::PlacedImages,
                    chunk_index: 1,
                    chunk_count: 2,
                    bookmark_path: Vec::new(),
                }),
                ..NativeMutationsFile::default()
            },
            modified_at,
        )
        .unwrap();

        let loaded = Document::load(&pdf_path).unwrap();
        let mut names = get_page_annots(&loaded, page_id)
            .unwrap()
            .iter()
            .filter_map(|annotation| annotation.as_reference().ok())
            .filter_map(|annotation_id| loaded.get_dictionary(annotation_id).ok())
            .filter_map(|annotation| annotation.get(b"NM").ok().and_then(pdf_string_to_text))
            .collect::<Vec<_>>();
        assert_eq!(names.len(), 17);
        names.sort();
        names.dedup();
        assert_eq!(names.len(), 17);
        assert!(names.iter().any(|name| {
            name == "0:16:D:20260829121300+04'00'"
        }));

    }

    #[test]
    fn reopens_updates_and_deletes_a_placed_image_without_orphan_stamps() {
        let _sidecar_cleanup = PlacedImageTestCleanup;
        let (mut document, page_id) = create_test_document();
        let pdf_path = temp_pdf_path("update-canonical-placed-image");
        let mut original_bytes = Vec::new();
        document.save_to(&mut original_bytes).unwrap();
        write(&pdf_path, &original_bytes).unwrap();

        let mut first = placed_jpeg_mutation();
        first.stable_key = Some("placed-image-app-1".to_string());
        append_native_mutations(
            &pdf_path,
            &pdf_path,
            &NativeMutationsFile {
                placed_images: vec![first],
                ..NativeMutationsFile::default()
            },
            "D:20260829121000+04'00'",
        )
        .unwrap();

        let seeded = Document::load(&pdf_path).unwrap();
        let stamp_ref = get_page_annots(&seeded, page_id).unwrap()[0]
            .as_reference()
            .unwrap();
        let appearance_refs = placed_image_appearance_refs(&seeded, stamp_ref).unwrap();
        drop(seeded);

        let mut mismatched = placed_jpeg_mutation();
        mismatched.stable_key = Some("placed-image-other".to_string());
        mismatched.annotation_id = Some(format!("{} {} R", stamp_ref.0, stamp_ref.1));
        let error = append_native_mutations(
            &pdf_path,
            &pdf_path,
            &NativeMutationsFile {
                placed_images: vec![mismatched],
                ..NativeMutationsFile::default()
            },
            "D:20260829121030+04'00'",
        )
        .unwrap_err();
        assert!(error.to_string().contains("stable identity does not match"));

        let mut updated = placed_jpeg_mutation();
        updated.stable_key = Some("placed-image-app-1".to_string());
        updated.annotation_id = Some(format!("{} {} R", stamp_ref.0, stamp_ref.1));
        updated.x = 0.5;
        updated.width = 0.2;
        append_native_mutations(
            &pdf_path,
            &pdf_path,
            &NativeMutationsFile {
                placed_images: vec![updated],
                ..NativeMutationsFile::default()
            },
            "D:20260829121100+04'00'",
        )
        .unwrap();

        let loaded = Document::load(&pdf_path).unwrap();
        let annots = get_page_annots(&loaded, page_id).unwrap();
        assert_eq!(annots.len(), 1);
        let updated_stamp_ref = annots[0].as_reference().unwrap();
        assert_eq!(updated_stamp_ref, stamp_ref);
        let stamp = loaded
            .get_dictionary(updated_stamp_ref)
            .unwrap();
        assert_eq!(
            placed_image_appearance_refs(&loaded, updated_stamp_ref),
            Some(appearance_refs),
        );
        assert_eq!(
            stamp.get(b"NM").ok().and_then(pdf_string_to_text).as_deref(),
            Some("placed-image-app-1"),
        );
        assert_eq!(
            stamp.get(b"M").ok().and_then(pdf_string_to_text).as_deref(),
            Some("D:20260829121100+04'00'"),
        );
        drop(loaded);

        append_native_mutations(
            &pdf_path,
            &pdf_path,
            &NativeMutationsFile {
                deletes: vec![AnnotationDelete {
                    page_index: 0,
                    object_number: Some(updated_stamp_ref.0),
                    generation_number: Some(updated_stamp_ref.1),
                    stable_key: Some("placed-image-app-1".to_string()),
                    created_at: None,
                }],
                ..NativeMutationsFile::default()
            },
            "D:20260829121200+04'00'",
        )
        .unwrap();

        let deleted = Document::load(&pdf_path).unwrap();
        assert!(get_page_annots(&deleted, page_id).unwrap().is_empty());
        assert!(matches!(deleted.get_object(stamp_ref), Ok(Object::Null) | Err(_)));
        // Appearance and image XObjects can be shared by surviving stamps.
        assert!(deleted.get_object(appearance_refs.0).unwrap().as_stream().is_ok());
        assert!(deleted.get_object(appearance_refs.1).unwrap().as_stream().is_ok());

        let _ = remove_file(pdf_path);
    }

#[test]
fn editing_a_stamp_preserves_shared_appearance_and_raster_pixels_in_both_writers() {
    let _cleanup = PlacedImageTestCleanup;
    for append in [false, true] {
        for raster in [false, true] {
            for shared_form in [false, true] {
                let (mut source, page) = create_test_document();
                source
                    .get_dictionary_mut(page)
                    .unwrap()
                    .set("Resources", Dictionary::new());
                let mut jpeg = Vec::new();
                jpeg_encoder::Encoder::new(&mut jpeg, 100)
                    .encode(&[255, 0, 0, 0, 0, 255], 2, 1, jpeg_encoder::ColorType::Rgb)
                    .unwrap();
                let mut image = placed_jpeg_mutation();
                write(&image.bytes_path, &jpeg).unwrap();
                image.byte_length = jpeg.len() as u64;
                image.sha256 = sha256_hex(&jpeg);
                image.stable_key = Some("edited-stamp".into());
                image.rotation_degrees = Some(0.0);
                apply_placed_images(
                    &mut source,
                    std::slice::from_ref(&image),
                    vec![jpeg],
                    0,
                    "D:20261105000000Z",
                    &mut None,
                )
                .unwrap();
                let edited = get_page_annots(&source, page).unwrap()[0]
                    .as_reference()
                    .unwrap();
                let (form, pixels) = placed_image_appearance_refs(&source, edited).unwrap();
                let other_form = if shared_form {
                    form
                } else {
                    source.add_object(source.get_object(form).unwrap().clone())
                };
                let mut other = source.get_dictionary(edited).unwrap().clone();
                other.set("NM", Object::string_literal("other-stamp"));
                other.set("Rect", vec![130.into(), 55.into(), 190.into(), 75.into()]);
                other.set("AP", dictionary! {"N" => other_form});
                let other = source.add_object(other);
                source.get_dictionary_mut(page).unwrap().set(
                    "Annots",
                    vec![Object::Reference(edited), Object::Reference(other)],
                );
                let before = temp_pdf_path("shared-stamp-before");
                let after = temp_pdf_path("shared-stamp-after");
                source.save(&before).unwrap();
                let form_bytes = source
                    .get_object(other_form)
                    .unwrap()
                    .as_stream()
                    .unwrap()
                    .content
                    .clone();
                let image_bytes = source
                    .get_object(pixels)
                    .unwrap()
                    .as_stream()
                    .unwrap()
                    .content
                    .clone();
                let mutation = if raster {
                    let mut replacement = Vec::new();
                    jpeg_encoder::Encoder::new(&mut replacement, 100)
                        .encode(
                            &[0, 255, 0, 255, 255, 0],
                            2,
                            1,
                            jpeg_encoder::ColorType::Rgb,
                        )
                        .unwrap();
                    write(&image.bytes_path, &replacement).unwrap();
                    image.byte_length = replacement.len() as u64;
                    image.sha256 = sha256_hex(&replacement);
                    NativeMutationsFile {
                        placed_images: vec![image],
                        ..Default::default()
                    }
                } else {
                    let update = serde_json::from_value(serde_json::json!({
                        "pageIndex": 0, "stableKey": "edited-stamp", "x": 0.1, "y": 0.25,
                        "width": 0.3, "height": 0.2, "rotationDegrees": 90,
                    }))
                    .unwrap();
                    NativeMutationsFile {
                        placed_image_geometry_updates: vec![update],
                        ..Default::default()
                    }
                };
                let mut saved = recovery_save(source, &mutation, append);
                saved.save(&after).unwrap();
                let reopened = Document::load(&after).unwrap();
                let other_refs = placed_image_appearance_refs(&reopened, other).unwrap();
                assert_eq!(other_refs, (other_form, pixels));
                assert_eq!(reopened.get_object(other_form).unwrap().as_stream().unwrap().content, form_bytes,
                    "other stamp appearance changed: append={append}, raster={raster}, shared_form={shared_form}");
                assert_eq!(
                    reopened
                        .get_object(pixels)
                        .unwrap()
                        .as_stream()
                        .unwrap()
                        .content,
                    image_bytes
                );
                let render = |path: &Path, x: &str| {
                    let rendered = std::process::Command::new(markup_external_tool::tool_path(
                        "PDFTOPPM_PATH",
                        "poppler",
                        "pdftoppm",
                    ))
                        .args([
                            "-singlefile",
                            "-r",
                            "72",
                            "-x",
                            x,
                            "-y",
                            "0",
                            "-W",
                            "80",
                            "-H",
                            "100",
                        ])
                        .arg(path)
                        .output()
                        .unwrap();
                    assert!(
                        rendered.status.success(),
                        "{}",
                        String::from_utf8_lossy(&rendered.stderr)
                    );
                    rendered.stdout
                };
                assert_eq!(
                    render(&before, "120"),
                    render(&after, "120"),
                    "untouched stamp's pixels changed"
                );
                assert_ne!(
                    render(&before, "0"),
                    render(&after, "0"),
                    "edited stamp did not change"
                );
                // After detaching, a second identical edit must reuse its private graph.
                let private = placed_image_appearance_refs(&reopened, edited).unwrap();
                let again = recovery_save(reopened, &mutation, append);
                assert_eq!(
                    placed_image_appearance_refs(&again, edited).unwrap(),
                    private
                );
                remove_file(before).unwrap();
                remove_file(after).unwrap();
            }
        }
    }
}

fn solid_rgb_jpeg(width: u16, height: u16, rgb: [u8; 3]) -> Vec<u8> {
    let mut pixels = Vec::with_capacity(usize::from(width) * usize::from(height) * 3);
    for _ in 0..(usize::from(width) * usize::from(height)) {
        pixels.extend_from_slice(&rgb);
    }
    let mut encoded = Vec::new();
    jpeg_encoder::Encoder::new(&mut encoded, 100)
        .encode(&pixels, width, height, jpeg_encoder::ColorType::Rgb)
        .unwrap();
    encoded
}

fn parse_ppm_pixel(ppm: &[u8], x: usize, y: usize) -> [u8; 3] {
    let mut pos = 0usize;
    let mut tokens = Vec::with_capacity(4);
    while tokens.len() < 4 {
        while pos < ppm.len() && ppm[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos < ppm.len() && ppm[pos] == b'#' {
            while pos < ppm.len() && ppm[pos] != b'\n' {
                pos += 1;
            }
            continue;
        }
        let start = pos;
        while pos < ppm.len() && !ppm[pos].is_ascii_whitespace() {
            pos += 1;
        }
        tokens.push(std::str::from_utf8(&ppm[start..pos]).unwrap());
    }
    assert_eq!(tokens[0], "P6");
    let width: usize = tokens[1].parse().unwrap();
    let height: usize = tokens[2].parse().unwrap();
    assert!(x < width && y < height, "pixel ({x},{y}) outside {width}x{height}");
    let data = &ppm[pos + 1..];
    let offset = (y * width + x) * 3;
    [data[offset], data[offset + 1], data[offset + 2]]
}

fn build_nested_managed_stamp_document(
    rgb: [u8; 3],
) -> (Document, ObjectId, ObjectId, ObjectId, ObjectId, ObjectId, Vec<u8>) {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    let contents_id = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
    let jpeg = solid_rgb_jpeg(16, 16, rgb);
    let image_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 16,
            "Height" => 16,
            "BitsPerComponent" => 8,
            "ColorSpace" => "DeviceRGB",
            "Filter" => "DCTDecode",
        },
        jpeg.clone(),
    ));
    let inner_form_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 1.into(), 1.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! { "Photo" => image_id },
            },
        },
        b"/Photo Do\n".to_vec(),
    ));
    let outer_form_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 60.into(), 30.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! { "Nested" => inner_form_id },
            },
        },
        b"q 60 0 0 30 0 0 cm /Nested Do Q\n".to_vec(),
    ));
    let stamp_id = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Stamp",
        "Rect" => vec![40.into(), 110.into(), 100.into(), 140.into()],
        "AP" => dictionary! { "N" => outer_form_id },
        "EVBPlacedImage" => true,
        "NM" => Object::string_literal("nested-stamp"),
        "F" => 4,
    });
    doc.set_object(
        page_id,
        dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            "Contents" => contents_id,
            "Resources" => Dictionary::new(),
            "Annots" => vec![Object::Reference(stamp_id)],
        },
    );
    doc.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        },
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    (doc, page_id, stamp_id, outer_form_id, inner_form_id, image_id, jpeg)
}

#[test]
fn nested_managed_stamp_moves_resizes_reuses_image_and_renders_at_new_coordinates() {
    let (mut doc, _page_id, stamp_id, outer_form_id, _inner_form_id, image_id, jpeg) =
        build_nested_managed_stamp_document([220, 20, 20]);
    let pdf_path = temp_pdf_path("nested-managed-stamp");
    let _cleanup = PlacedImageContinuationCleanup {
        pdf_path: pdf_path.clone(),
    };
    doc.save(&pdf_path).unwrap();

    // Parse through the indexed structural loader (unread base streams materialized
    // via dictionary-only discovery before content verification).
    let file_bytes = read(&pdf_path).unwrap();
    let indexed_ndjson = annotation_parse_from_source(
        file_bytes.as_slice(),
        file_bytes.len() as u64,
        ANNOTATION_PARSE_CHUNK_BYTES,
    )
    .unwrap();
    let indexed_records: Vec<serde_json::Value> = std::str::from_utf8(&indexed_ndjson)
        .unwrap()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let indexed_stamp = indexed_records
        .iter()
        .filter_map(|record| record.get("entries")?.as_array())
        .flatten()
        .find(|entry| entry.get("kind").and_then(|v| v.as_str()) == Some("stamp"))
        .unwrap_or_else(|| panic!("expected indexed stamp entry, got {indexed_records:?}"));
    assert_eq!(indexed_stamp["image"]["objectNumber"], u64::from(image_id.0));

    let parsed = collect_parsed_annotations(&Document::load(&pdf_path).unwrap(), "D:20261202120000Z")
        .unwrap();
    let stamp = match parsed.as_slice() {
        [PdfAnnotationParseEntry::Stamp(stamp)] => stamp,
        other => panic!("expected editable nested stamp, got {other:?}"),
    };
    assert_eq!(stamp.object_number, u64::from(stamp_id.0));
    assert_eq!(stamp.image.object_number, u64::from(image_id.0));
    assert_eq!(stamp.image.byte_length, jpeg.len() as u64);
    assert_eq!(stamp.image.sha256, sha256_hex(&jpeg));
    assert!((stamp.rect.left - 0.2).abs() < 1e-6);
    assert!((stamp.rect.top - 0.3).abs() < 1e-6);
    assert!((stamp.rect.width - 0.3).abs() < 1e-6);
    assert!((stamp.rect.height - 0.15).abs() < 1e-6);
    assert_eq!(stamp.rotation, 0.0);

    // Move and resize through the real incremental append entry point.
    let update: PlacedImageGeometryUpdate = serde_json::from_value(serde_json::json!({
        "pageIndex": 0,
        "stableKey": "nested-stamp",
        "x": 0.50,
        "y": 0.55,
        "width": 0.40,
        "height": 0.25,
        "rotationDegrees": 0,
        "sourceImage": stamp.image,
    }))
    .unwrap();
    append_native_mutations(
        &pdf_path,
        &pdf_path,
        &NativeMutationsFile {
            placed_image_geometry_updates: vec![update],
            ..Default::default()
        },
        "D:20261202120100Z",
    )
    .unwrap();

    // Reopen, confirm image reuse and updated geometry, and verify pixels with pdftoppm.
    let reopened = Document::load(&pdf_path).unwrap();
    assert_eq!(
        placed_image_appearance_refs(&reopened, stamp_id),
        Some((outer_form_id, image_id))
    );
    let reparsed = collect_parsed_annotations(&reopened, "D:20261202120100Z").unwrap();
    let moved = match reparsed.as_slice() {
        [PdfAnnotationParseEntry::Stamp(stamp)] => stamp,
        other => panic!("expected reparsed moved stamp, got {other:?}"),
    };
    assert_eq!(moved.image.object_number, u64::from(image_id.0));
    assert_eq!(moved.image.sha256, sha256_hex(&jpeg));
    assert!((moved.rect.left - 0.50).abs() < 1e-6);
    assert!((moved.rect.top - 0.55).abs() < 1e-6);
    assert!((moved.rect.width - 0.40).abs() < 1e-6);
    assert!((moved.rect.height - 0.25).abs() < 1e-6);

    let rendered = std::process::Command::new(markup_external_tool::tool_path(
        "PDFTOPPM_PATH",
        "poppler",
        "pdftoppm",
    ))
    .args(["-singlefile", "-r", "72"])
    .arg(&pdf_path)
    .output()
    .unwrap();
    assert!(
        rendered.status.success(),
        "{}",
        String::from_utf8_lossy(&rendered.stderr)
    );
    // Old Rect [40 110 100 140] on 200x200 page -> top-down center (70, 75) must now be white.
    let old_pixel = parse_ppm_pixel(&rendered.stdout, 70, 75);
    assert!(
        old_pixel[0] > 240 && old_pixel[1] > 240 && old_pixel[2] > 240,
        "old stamp coordinates should be white, got {old_pixel:?}"
    );
    // New Rect [100 40 180 90] on 200x200 page -> top-down center (140, 135) must now be red.
    let new_pixel = parse_ppm_pixel(&rendered.stdout, 140, 135);
    assert!(
        new_pixel[0] > 180 && new_pixel[1] < 60 && new_pixel[2] < 60,
        "new stamp coordinates should be red, got {new_pixel:?}"
    );
}

#[test]
fn nested_stamp_sharing_intermediate_form_preserves_sibling_on_edit() {
    let _cleanup = PlacedImageTestCleanup;
    for append in [false, true] {
        for raster in [false, true] {
            for share_top_form in [false, true] {
                let (mut source, page_id, edited_id, outer_form_id, inner_form_id, image_id, _) =
                    build_nested_managed_stamp_document([220, 20, 20]);
                let sibling_ap_id = if share_top_form {
                    outer_form_id
                } else {
                    source.add_object(Stream::new(
                        dictionary! {
                            "Type" => "XObject",
                            "Subtype" => "Form",
                            "BBox" => vec![0.into(), 0.into(), 60.into(), 30.into()],
                            "Resources" => dictionary! {
                                "XObject" => dictionary! { "Nested" => inner_form_id },
                            },
                        },
                        b"q 60 0 0 30 0 0 cm /Nested Do Q\n".to_vec(),
                    ))
                };
                let sibling_id = source.add_object(dictionary! {
                    "Type" => "Annot",
                    "Subtype" => "Stamp",
                    "Rect" => vec![120.into(), 110.into(), 180.into(), 140.into()],
                    "AP" => dictionary! { "N" => sibling_ap_id },
                    "EVBPlacedImage" => true,
                    "NM" => Object::string_literal("sibling-nested-stamp"),
                    "F" => 4,
                });
                source.get_dictionary_mut(page_id).unwrap().set(
                    "Annots",
                    vec![Object::Reference(edited_id), Object::Reference(sibling_id)],
                );
                let orig_image_bytes = source
                    .get_object(image_id)
                    .unwrap()
                    .as_stream()
                    .unwrap()
                    .content
                    .clone();
                let orig_inner_bytes = source
                    .get_object(inner_form_id)
                    .unwrap()
                    .as_stream()
                    .unwrap()
                    .content
                    .clone();
                let mutation = if raster {
                    let replacement = solid_rgb_jpeg(16, 16, [20, 200, 40]);
                    let mut image = placed_jpeg_mutation();
                    write(&image.bytes_path, &replacement).unwrap();
                    image.byte_length = replacement.len() as u64;
                    image.sha256 = sha256_hex(&replacement);
                    image.stable_key = Some("nested-stamp".into());
                    image.x = 0.1;
                    image.y = 0.6;
                    image.width = 0.3;
                    image.height = 0.15;
                    image.rotation_degrees = Some(0.0);
                    NativeMutationsFile {
                        placed_images: vec![image],
                        ..Default::default()
                    }
                } else {
                    let update: PlacedImageGeometryUpdate =
                        serde_json::from_value(serde_json::json!({
                            "pageIndex": 0,
                            "stableKey": "nested-stamp",
                            "x": 0.1,
                            "y": 0.6,
                            "width": 0.3,
                            "height": 0.15,
                            "rotationDegrees": 0,
                        }))
                        .unwrap();
                    NativeMutationsFile {
                        placed_image_geometry_updates: vec![update],
                        ..Default::default()
                    }
                };
                let saved = recovery_save(source, &mutation, append);
                assert_eq!(
                    placed_image_appearance_refs(&saved, sibling_id),
                    Some((sibling_ap_id, image_id)),
                    "sibling refs changed: append={append}, raster={raster}, share_top_form={share_top_form}"
                );
                assert_eq!(
                    saved.get_object(image_id).unwrap().as_stream().unwrap().content,
                    orig_image_bytes,
                    "shared image was overwritten: append={append}, raster={raster}, share_top_form={share_top_form}"
                );
                assert_eq!(
                    saved.get_object(inner_form_id).unwrap().as_stream().unwrap().content,
                    orig_inner_bytes
                );
                if share_top_form {
                    let (edited_ap, _) = placed_image_appearance_refs(&saved, edited_id).unwrap();
                    assert_ne!(
                        edited_ap, sibling_ap_id,
                        "shared outer Form must copy-on-write"
                    );
                }
            }
        }
    }
}

#[test]
fn unrebuildable_stamps_classify_as_foreign_and_refuse_geometry_mutations() {
    let assert_foreign_and_refused = |label: &str, mut doc: Document| {
        let parsed = collect_parsed_annotations(&doc, "D:20261202120000Z").unwrap();
        assert!(
            matches!(parsed.as_slice(), [PdfAnnotationParseEntry::Foreign(_)]),
            "{label}: expected Foreign at parse time, got {parsed:?}"
        );
        let update: PlacedImageGeometryUpdate = serde_json::from_value(serde_json::json!({
            "pageIndex": 0,
            "stableKey": "nested-stamp",
            "x": 0.4,
            "y": 0.4,
            "width": 0.3,
            "height": 0.15,
            "rotationDegrees": 0,
        }))
        .unwrap();
        let mutation = NativeMutationsFile {
            placed_image_geometry_updates: vec![update],
            ..Default::default()
        };
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        assert!(
            append_native_mutations_to_bytes(&bytes, &mutation, "D:20261202120100Z").is_err(),
            "{label}: incremental append must refuse geometry mutation"
        );
        assert!(
            apply_native_mutations(&mut doc, &mutation, "D:20261202120100Z").is_err(),
            "{label}: full rewrite must refuse geometry mutation"
        );
    };

    // 1. Sibling draw (extra filled rectangle beside Do)
    {
        let (mut doc, _, _, outer_id, _, _, _) = build_nested_managed_stamp_document([200, 0, 0]);
        doc.get_object_mut(outer_id)
            .unwrap()
            .as_stream_mut()
            .unwrap()
            .content = b"q 1 0 0 rg 0 0 10 10 re f 60 0 0 30 0 0 cm /Nested Do Q\n".to_vec();
        assert_foreign_and_refused("sibling-draw", doc);
    }

    // 2. Multiple XObjects in Resources
    {
        let (mut doc, _, _, _, inner_id, image_id, _) =
            build_nested_managed_stamp_document([200, 0, 0]);
        let inner = doc.get_object_mut(inner_id).unwrap().as_stream_mut().unwrap();
        inner.dict.set(
            "Resources",
            dictionary! {
                "XObject" => dictionary! { "Photo" => image_id, "Extra" => image_id },
            },
        );
        assert_foreign_and_refused("multiple-xobjects", doc);
    }

    // 3. Nested mask (SMask on terminal image under nested Form chain)
    {
        let (mut doc, _, _, _, _, image_id, _) = build_nested_managed_stamp_document([200, 0, 0]);
        let mask_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 16,
                "Height" => 16,
                "BitsPerComponent" => 8,
                "ColorSpace" => "DeviceGray",
            },
            vec![128u8; 256],
        ));
        doc.get_object_mut(image_id)
            .unwrap()
            .as_stream_mut()
            .unwrap()
            .dict
            .set("SMask", mask_id);
        assert_foreign_and_refused("nested-smask", doc);
    }

    // 4. Transparency group on Form
    {
        let (mut doc, _, _, _, inner_id, _, _) = build_nested_managed_stamp_document([200, 0, 0]);
        doc.get_object_mut(inner_id)
            .unwrap()
            .as_stream_mut()
            .unwrap()
            .dict
            .set(
                "Group",
                dictionary! { "Type" => "Group", "S" => "Transparency" },
            );
        assert_foreign_and_refused("transparency-group", doc);
    }

    // 5. Clipping operators in content stream
    {
        let (mut doc, _, _, outer_id, _, _, _) = build_nested_managed_stamp_document([200, 0, 0]);
        doc.get_object_mut(outer_id)
            .unwrap()
            .as_stream_mut()
            .unwrap()
            .content = b"q 0 0 30 30 re W n 60 0 0 30 0 0 cm /Nested Do Q\n".to_vec();
        assert_foreign_and_refused("clipping-operator", doc);
    }

    // 6. BBox clipping (transformed image extends outside inner Form BBox)
    {
        let (mut doc, _, _, _, inner_id, _, _) = build_nested_managed_stamp_document([200, 0, 0]);
        doc.get_object_mut(inner_id)
            .unwrap()
            .as_stream_mut()
            .unwrap()
            .dict
            .set("BBox", vec![0.into(), 0.into(), 0.5_f32.into(), 1.into()]);
        assert_foreign_and_refused("bbox-clipping", doc);
    }

    // 7. Extra paint state (gs)
    {
        let (mut doc, _, _, outer_id, _, _, _) = build_nested_managed_stamp_document([200, 0, 0]);
        doc.get_object_mut(outer_id)
            .unwrap()
            .as_stream_mut()
            .unwrap()
            .content = b"q /GS1 gs 60 0 0 30 0 0 cm /Nested Do Q\n".to_vec();
        assert_foreign_and_refused("extra-paint-state", doc);
    }

    // 8. Skewed / sheared matrix
    {
        let (mut doc, _, _, outer_id, _, _, _) = build_nested_managed_stamp_document([200, 0, 0]);
        doc.get_object_mut(outer_id)
            .unwrap()
            .as_stream_mut()
            .unwrap()
            .content = b"q 60 0 15 30 0 0 cm /Nested Do Q\n".to_vec();
        assert_foreign_and_refused("skewed-matrix", doc);
    }

    // 9. Flipped matrix (negative determinant)
    {
        let (mut doc, _, _, outer_id, _, _, _) = build_nested_managed_stamp_document([200, 0, 0]);
        doc.get_object_mut(outer_id)
            .unwrap()
            .as_stream_mut()
            .unwrap()
            .content = b"q -60 0 0 30 60 0 cm /Nested Do Q\n".to_vec();
        assert_foreign_and_refused("flipped-matrix", doc);
    }

    // 10. Unbalanced q/Q
    {
        let (mut doc, _, _, outer_id, _, _, _) = build_nested_managed_stamp_document([200, 0, 0]);
        doc.get_object_mut(outer_id)
            .unwrap()
            .as_stream_mut()
            .unwrap()
            .content = b"q 60 0 0 30 0 0 cm /Nested Do\n".to_vec();
        assert_foreign_and_refused("unbalanced-q", doc);
    }

    // 11. Form XObject cycle
    {
        let (mut doc, _, _, outer_id, inner_id, _, _) =
            build_nested_managed_stamp_document([200, 0, 0]);
        doc.get_object_mut(inner_id)
            .unwrap()
            .as_stream_mut()
            .unwrap()
            .dict
            .set(
                "Resources",
                dictionary! {
                    "XObject" => dictionary! { "Loop" => outer_id },
                },
            );
        assert_foreign_and_refused("form-cycle", doc);
    }

    // 12. Unread base stream Form must never be mistaken for an empty Form
    {
        let (mut doc, _, _, outer_id, _, _, _) = build_nested_managed_stamp_document([200, 0, 0]);
        let mut dict = doc
            .get_object(outer_id)
            .unwrap()
            .as_stream()
            .unwrap()
            .dict
            .clone();
        dict.set("Length", 32);
        doc.set_object(outer_id, Object::Stream(Stream::with_position(dict, 0)));
        let parsed = collect_parsed_annotations(&doc, "D:20261202120000Z").unwrap();
        assert!(
            matches!(
                parsed.as_slice(),
                [PdfAnnotationParseEntry::Foreign(foreign)]
                if foreign.reason.contains("unavailable")
            ),
            "unread Form must report unavailable stream, got {parsed:?}"
        );
    }
}

/// Counts how many stored objects an edit reads.
struct CountingStore {
    document: Document,
    reads: std::cell::Cell<usize>,
}

impl PdfObjectSource for CountingStore {
    fn stored_object(&self, object_id: ObjectId) -> Option<&Object> {
        self.reads.set(self.reads.get() + 1);
        self.document.stored_object(object_id)
    }

    fn page_ids(&self) -> BTreeMap<u32, ObjectId> {
        self.document.page_ids()
    }

    fn root_id(&self) -> Result<ObjectId> {
        self.document.root_id()
    }
}

impl PdfObjectStore for CountingStore {
    fn object_mut(&mut self, object_id: ObjectId) -> Result<&mut Object> {
        self.document.object_mut(object_id)
    }

    fn delete_object(&mut self, object_id: ObjectId) {
        self.document.delete_object(object_id);
    }

    fn stored_objects(&self) -> impl Iterator<Item = (ObjectId, &Object)> {
        self.document.stored_objects()
    }

    fn max_id(&self) -> u32 {
        PdfObjectStore::max_id(&self.document)
    }

    fn new_object_id(&mut self) -> ObjectId {
        self.document.new_object_id()
    }

    fn put_object(&mut self, object_id: ObjectId, object: Object) {
        self.document.put_object(object_id, object);
    }
}

/// A page with `count` placed pictures, `stamp-0` and up, in a document with `extra` other objects.
fn document_with_stamps(count: usize, extra: usize) -> (Document, Vec<PlacedImage>, Vec<ObjectId>) {
    let (mut document, page) = create_test_document();
    let images = (0..count)
        .map(|index| {
            let mut image = placed_jpeg_mutation();
            image.stable_key = Some(format!("stamp-{index}"));
            image
        })
        .collect::<Vec<_>>();
    let bytes = vec![minimal_jpeg_bytes(); count];
    apply_placed_images(&mut document, &images, bytes, 0, "D:20261225000000Z", &mut None).unwrap();
    let others = (0..extra)
        .map(|index| Object::Reference(document.add_object(Object::Integer(index as i64))))
        .collect::<Vec<_>>();
    let root = document.root_id().unwrap();
    document
        .get_dictionary_mut(root)
        .unwrap()
        .set("Others", others);
    let stamps = get_page_annots(&document, page)
        .unwrap()
        .iter()
        .map(|annotation| annotation.as_reference().unwrap())
        .collect();
    (document, images, stamps)
}

fn moved_to(key: &str, x: f64) -> PlacedImageGeometryUpdate {
    serde_json::from_value(serde_json::json!({
        "pageIndex": 0, "stableKey": key, "x": x, "y": 0.25,
        "width": 0.3, "height": 0.2, "rotationDegrees": 90,
    }))
    .unwrap()
}

#[test]
fn many_edited_stamps_walk_the_document_once() {
    let _cleanup = PlacedImageTestCleanup;
    const OTHERS: usize = 2_000;
    let (document, images, stamps) = document_with_stamps(8, OTHERS);
    let refs = |document: &Document| {
        stamps
            .iter()
            .map(|stamp| placed_image_appearance_refs(document, *stamp).unwrap())
            .collect::<Vec<_>>()
    };
    let before = refs(&document);
    let mut store = CountingStore {
        document,
        reads: Default::default(),
    };

    let bytes = vec![minimal_jpeg_bytes(); images.len()];
    apply_placed_images(&mut store, &images, bytes, 0, "D:20261225000001Z", &mut None).unwrap();
    let replaced = store.reads.take();
    let updates = (0..images.len())
        .map(|index| moved_to(&format!("stamp-{index}"), 0.5))
        .collect::<Vec<_>>();
    apply_placed_image_geometry_updates(&mut store, &updates, "D:20261225000002Z", &mut None)
        .unwrap();
    let moved = store.reads.take();

    assert_eq!(refs(&store.document), before, "a private picture is edited in place");
    assert!(
        replaced < 2 * OTHERS && moved < 2 * OTHERS,
        "{replaced} reads to replace, {moved} to move, among {OTHERS} other objects"
    );
}

#[test]
fn edited_stamps_that_share_a_picture_do_not_overwrite_each_other() {
    let _cleanup = PlacedImageTestCleanup;
    for shared_form in [false, true] {
        let (mut document, images, stamps) = document_with_stamps(2, 0);
        let (form, pixels) = placed_image_appearance_refs(&document, stamps[0]).unwrap();
        let other_form = if shared_form {
            form
        } else {
            let copy = document.get_object(form).unwrap().clone();
            document.add_object(copy)
        };
        document
            .get_dictionary_mut(stamps[1])
            .unwrap()
            .set("AP", dictionary! {"N" => other_form});
        assert_eq!(
            placed_image_appearance_refs(&document, stamps[1]).unwrap(),
            (other_form, pixels)
        );

        let updates = [moved_to("stamp-0", 0.1), moved_to("stamp-1", 0.6)];
        let mut moved = document.clone();
        apply_placed_image_geometry_updates(&mut moved, &updates, "D:20261225000001Z", &mut None)
            .unwrap();
        let forms = stamps
            .iter()
            .map(|stamp| placed_image_appearance_refs(&moved, *stamp).unwrap())
            .collect::<Vec<_>>();
        assert_ne!(forms[0].0, forms[1].0, "shared_form={shared_form}");
        assert_eq!((forms[0].1, forms[1].1), (pixels, pixels));

        let mut second = minimal_jpeg_bytes();
        second.splice(2..2, [0xFF, 0xFE, 0x00, 0x03, 0x42]);
        let bytes = vec![minimal_jpeg_bytes(), second];
        apply_placed_images(&mut document, &images, bytes.clone(), 0, "D:20261225000001Z", &mut None)
            .unwrap();
        for (stamp, bytes) in stamps.iter().zip(bytes) {
            let (_, image) = placed_image_appearance_refs(&document, *stamp).unwrap();
            let image = document.get_object(image).unwrap().as_stream().unwrap();
            assert!(image.content == bytes, "shared_form={shared_form}");
        }
    }
}

/// `cargo test --release ... -- --ignored --nocapture` prints the time.
#[test]
#[ignore = "measurement"]
fn time_to_move_200_pictures_among_200_000_objects() {
    let _cleanup = PlacedImageTestCleanup;
    let (mut document, images, _) = document_with_stamps(200, 200_000);
    let updates = (0..images.len())
        .map(|index| moved_to(&format!("stamp-{index}"), 0.5))
        .collect::<Vec<_>>();
    let start = std::time::Instant::now();
    apply_placed_image_geometry_updates(&mut document, &updates, "D:20261225000001Z", &mut None)
        .unwrap();
    println!("moved {} pictures in {:?}", images.len(), start.elapsed());
}
