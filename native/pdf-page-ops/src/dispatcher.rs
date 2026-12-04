use super::*;

pub(crate) enum Operation {
    SplitPages {
        instructions_file: PathBuf,
    },
    OverlayText {
        source_path: PathBuf,
        instructions_file: PathBuf,
    },
    OcrTextLayer {
        instructions_file: PathBuf,
    },
    ReplacePageImages {
        instructions_file: PathBuf,
    },
    ClassifyPageImages {
        pages_file: Option<PathBuf>,
    },
    InspectPdfOptimize,
    RecompressImages {
        instructions_file: PathBuf,
    },
    OcrTextVisibility {
        pages_file: PathBuf,
        /// Also report the text of each page's EVB OCR layer.
        with_evb_ocr_text: bool,
        /// Instead of reporting visibility, output an incremental append omitting marked EVB streams.
        strip_evb_ocr_increment: bool,
    },
    Crop {
        pages_file: PathBuf,
        margins: CropMargins,
    },
    RemoveCrop {
        pages_file: PathBuf,
    },
    SaveMutations {
        mutations_file: PathBuf,
        modified_at: String,
        append: bool,
        append_in_place: bool,
        identity_bindings_file: Option<PathBuf>,
        source_path: Option<PathBuf>,
    },
    TextBoxAppearance {
        metadata_file: PathBuf,
    },
    ParseAnnotations {
        modified_at: String,
        pages_file: Option<PathBuf>,
    },
    AnnotationNameIndex,
    EmbeddedShapeIndex,
    PdfConformance {
        strict: bool,
        with_markers: bool,
        markers_only: bool,
    },
    AppendAdmission,
    RepairPageTree,
    Decrypt {
        password_file: Option<PathBuf>,
    },
    PageGeometry {
        page_number: u32,
    },
    PageSizes {
        metadata_only: bool,
    },
    /// delete-pages, extract-pages, reorder-pages, insert-pages and
    /// merge-pages: a new file from the input and each `--source`.
    PageStructure {
        command: PageStructureCommand,
        sources: Vec<PathBuf>,
    },
    ReadDocumentCatalog(Option<PathBuf>),
    PrintLayout {
        view_mode: PrintViewMode,
        orientation: PrintOrientation,
    },
}

pub(crate) enum PageStructureCommand {
    Delete(PathBuf),
    Extract(PathBuf),
    Reorder(PathBuf),
    Insert { after_page: u32 },
    Merge,
}

pub(crate) struct Config {
    pub(crate) operation: Operation,
    pub(crate) input_path: PathBuf,
    /// Absent for the queries that print their JSON result on stdout.
    pub(crate) output_path: Option<PathBuf>,
}

pub fn run_cli_entry(args: Vec<String>) -> Result<()> {
    let config = parse_args(args.into_iter())
        .map_err(|error| reclassify_domain_error(error, NativeErrorCode::InvalidRequest))?;
    mutate_pdf(config)
}

pub(crate) fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Config> {
    let command = args.next().ok_or("Missing command")?;
    let mut input_path = None;
    let mut sources = Vec::new();
    let mut after_page = None;
    let mut output_path = None;
    let mut pages_file = None;
    let mut mutations_file = None;
    let mut password_file = None;
    let mut identity_bindings_file = None;
    let mut metadata_file = None;
    let mut instructions_file = None;
    let mut modified_at = None;
    let mut top = None;
    let mut bottom = None;
    let mut left = None;
    let mut right = None;
    let mut page_number = None;
    let mut physical = false;
    let mut append = false;
    let mut with_evb_ocr_text = false;
    let mut strip_evb_ocr_increment = false;
    let mut append_in_place = false;
    let mut metadata_only = false;
    let mut strict = false;
    let mut with_markers = false;
    let mut markers_only = false;
    let mut view_mode = None;
    let mut orientation = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--input" => {
                input_path = Some(PathBuf::from(args.next().ok_or("Missing --input value")?))
            }
            "--source" => sources.push(PathBuf::from(args.next().ok_or("Missing --source value")?)),
            "--after-page" => {
                after_page = Some(
                    args.next()
                        .ok_or("Missing --after-page value")?
                        .parse::<u32>()?,
                )
            }
            "--output" => {
                output_path = Some(PathBuf::from(args.next().ok_or("Missing --output value")?))
            }
            "--metadata-file" => {
                metadata_file = Some(PathBuf::from(
                    args.next().ok_or("Missing --metadata-file value")?,
                ));
            }
            "--pages-file" => {
                pages_file = Some(PathBuf::from(
                    args.next().ok_or("Missing --pages-file value")?,
                ))
            }
            "--mutations-file" => {
                mutations_file = Some(PathBuf::from(
                    args.next().ok_or("Missing --mutations-file value")?,
                ))
            }
            "--identity-bindings-file" => {
                identity_bindings_file = Some(PathBuf::from(
                    args.next()
                        .ok_or("Missing --identity-bindings-file value")?,
                ))
            }
            "--password-file" if command != "decrypt" => {
                return Err("--password-file is only valid for decrypt".into());
            }
            "--password-file" => {
                password_file = Some(PathBuf::from(
                    args.next().ok_or("Missing --password-file value")?,
                ))
            }
            "--instructions-file" => {
                instructions_file = Some(PathBuf::from(
                    args.next().ok_or("Missing --instructions-file value")?,
                ))
            }
            "--modified-at" => {
                modified_at = Some(args.next().ok_or("Missing --modified-at value")?)
            }
            "--physical" if command == "crop" => physical = true,
            "--top" => {
                top = Some(parse_margin(
                    &args.next().ok_or("Missing --top value")?,
                    "top",
                )?)
            }
            "--bottom" => {
                bottom = Some(parse_margin(
                    &args.next().ok_or("Missing --bottom value")?,
                    "bottom",
                )?)
            }
            "--left" => {
                left = Some(parse_margin(
                    &args.next().ok_or("Missing --left value")?,
                    "left",
                )?)
            }
            "--right" => {
                right = Some(parse_margin(
                    &args.next().ok_or("Missing --right value")?,
                    "right",
                )?)
            }
            "--page" | "--page-number" => {
                let value = args.next().ok_or("Missing --page value")?;
                let parsed = value.parse::<u32>()?;
                if parsed == 0 {
                    return Err("Page number must be positive".into());
                }
                page_number = Some(parsed);
            }
            // Saves read the page tree through the file's index and keep no
            // ownership cache; the directory a host still names goes unused.
            "--annotation-ownership-cache" if command == "save-mutations" => {
                args.next()
                    .ok_or("Missing --annotation-ownership-cache value")?;
            }
            "--with-evb-ocr-text" => {
                with_evb_ocr_text = true;
            }
            "--strip-evb-ocr-increment" => {
                strip_evb_ocr_increment = true;
            }
            "--append" => {
                append = true;
            }
            "--append-in-place" => {
                append_in_place = true;
            }
            "--metadata-only" => {
                metadata_only = true;
            }
            "--strict" => {
                strict = true;
            }
            "--with-markers" => {
                with_markers = true;
            }
            "--markers-only" => {
                markers_only = true;
            }
            "--view-mode" => {
                view_mode = Some(PrintViewMode::parse(
                    &args.next().ok_or("Missing --view-mode value")?,
                )?)
            }
            "--orientation" => {
                orientation = Some(PrintOrientation::parse(
                    &args.next().ok_or("Missing --orientation value")?,
                )?)
            }
            _ => return Err(format!("Unknown argument: {arg}").into()),
        }
    }

    if metadata_only && command != "page-sizes" {
        return Err("--metadata-only is only valid for page-sizes".into());
    }
    if strict && command != "pdf-conformance" && command != "conformance" {
        return Err("--strict is only valid for pdf-conformance".into());
    }
    if with_markers && command != "pdf-conformance" && command != "conformance" {
        return Err("--with-markers is only valid for pdf-conformance".into());
    }
    if markers_only && command != "pdf-conformance" && command != "conformance" {
        return Err("--markers-only is only valid for pdf-conformance".into());
    }
    if markers_only && (strict || with_markers) {
        return Err("--markers-only cannot be combined with --strict or --with-markers".into());
    }

    if append_in_place && (!append || command != "save-mutations") {
        return Err("--append-in-place requires --append on save-mutations".into());
    }

    if sources.len() > 1 && command != "merge-pages" {
        return Err("--source is repeatable only for merge-pages".into());
    }
    let source_path = sources.first().cloned();

    if identity_bindings_file.is_some() && command != "save-mutations" {
        return Err("--identity-bindings-file is only valid for save-mutations".into());
    }

    let operation = match command.as_str() {
        "text-box-appearance" => Operation::TextBoxAppearance {
            metadata_file: metadata_file.ok_or("Missing --metadata-file value")?,
        },
        "split-pages" => Operation::SplitPages {
            instructions_file: instructions_file.ok_or("Missing --instructions-file value")?,
        },
        "overlay-text" => Operation::OverlayText {
            source_path: source_path.ok_or("Missing --source value")?,
            instructions_file: instructions_file.ok_or("Missing --instructions-file value")?,
        },
        "replace-page-images" => Operation::ReplacePageImages {
            instructions_file: instructions_file.ok_or("Missing --instructions-file value")?,
        },
        "classify-page-images" => Operation::ClassifyPageImages { pages_file },
        "inspect-pdf-optimize" => Operation::InspectPdfOptimize,
        "recompress-images" => Operation::RecompressImages {
            instructions_file: instructions_file.ok_or("Missing --instructions-file value")?,
        },
        "ocr-text-layer" => Operation::OcrTextLayer {
            instructions_file: instructions_file.ok_or("Missing --instructions-file value")?,
        },
        "ocr-text-visibility" => Operation::OcrTextVisibility {
            pages_file: pages_file.ok_or("Missing --pages-file value")?,
            with_evb_ocr_text,
            strip_evb_ocr_increment,
        },
        "crop" => Operation::Crop {
            pages_file: pages_file.ok_or("Missing --pages-file value")?,
            margins: CropMargins {
                physical,
                top: top.ok_or("Missing --top value")?,
                bottom: bottom.ok_or("Missing --bottom value")?,
                left: left.ok_or("Missing --left value")?,
                right: right.ok_or("Missing --right value")?,
            },
        },
        "remove-crop" => Operation::RemoveCrop {
            pages_file: pages_file.ok_or("Missing --pages-file value")?,
        },
        "save-mutations" => Operation::SaveMutations {
            mutations_file: mutations_file.ok_or("Missing --mutations-file value")?,
            modified_at: modified_at.ok_or("Missing --modified-at value")?,
            append,
            append_in_place,
            identity_bindings_file,
            source_path,
        },
        "parse-annotations" => Operation::ParseAnnotations {
            modified_at: modified_at.ok_or("Missing --modified-at value")?,
            pages_file,
        },
        "annotation-index" | "annotation-name-index" => Operation::AnnotationNameIndex,
        "embedded-shape-index" | "shape-index" => Operation::EmbeddedShapeIndex,
        "pdf-conformance" | "conformance" => Operation::PdfConformance {
            strict,
            with_markers,
            markers_only,
        },
        "append-admission" => Operation::AppendAdmission,
        "repair-page-tree" => Operation::RepairPageTree,
        "decrypt" => Operation::Decrypt { password_file },
        "page-geometry" | "get-page-geometry" => Operation::PageGeometry {
            page_number: page_number.ok_or("Missing --page value")?,
        },
        "page-sizes" => Operation::PageSizes { metadata_only },
        "delete-pages" | "extract-pages" | "reorder-pages" => {
            let pages_file = pages_file.ok_or("Missing --pages-file value")?;
            Operation::PageStructure {
                command: match command.as_str() {
                    "delete-pages" => PageStructureCommand::Delete(pages_file),
                    "extract-pages" => PageStructureCommand::Extract(pages_file),
                    _ => PageStructureCommand::Reorder(pages_file),
                },
                sources,
            }
        }
        "insert-pages" => Operation::PageStructure {
            command: PageStructureCommand::Insert {
                after_page: after_page.ok_or("Missing --after-page value")?,
            },
            sources,
        },
        "merge-pages" => Operation::PageStructure {
            command: PageStructureCommand::Merge,
            sources,
        },
        "read-document-catalog" => Operation::ReadDocumentCatalog(mutations_file),
        "print-layout" if pages_file.is_some() => {
            return Err("--pages-file is not valid for print-layout".into());
        }
        "print-layout" => Operation::PrintLayout {
            view_mode: view_mode.ok_or("Missing --view-mode value")?,
            orientation: orientation.ok_or("Missing --orientation value")?,
        },
        _ => return Err(format!("Unknown command: {command}").into()),
    };

    let prints_result = matches!(
        operation,
        Operation::PageGeometry { .. }
            | Operation::OcrTextVisibility { .. }
            | Operation::ClassifyPageImages { .. }
            | Operation::InspectPdfOptimize
            | Operation::PdfConformance { .. }
            | Operation::AppendAdmission
            | Operation::ReadDocumentCatalog(..)
    );
    if prints_result && output_path.is_some() {
        return Err(format!("{command} prints its result on stdout and takes no --output").into());
    }
    if !prints_result && output_path.is_none() {
        return Err("Missing --output value".into());
    }

    Ok(Config {
        operation,
        input_path: input_path.ok_or("Missing --input value")?,
        output_path,
    })
}

pub(crate) fn mutate_pdf(config: Config) -> Result<()> {
    match &config.operation {
        Operation::PdfConformance {
            strict,
            with_markers,
            markers_only,
        } => {
            return write_pdf_conformance(
                &config.input_path,
                *strict,
                *with_markers,
                *markers_only,
                &mut std::io::stdout().lock(),
            )
        }
        Operation::AppendAdmission => {
            return write_append_admission(&config.input_path, &mut std::io::stdout().lock())
        }
        Operation::InspectPdfOptimize => {
            return write_inspect_pdf_optimize_path(
                &config.input_path,
                &mut std::io::stdout().lock(),
            )
        }
        Operation::ReadDocumentCatalog(..) => {
            let source = &SourcePdf::open_path(&config.input_path)?.document;
            let catalog = match &config.operation {
                Operation::ReadDocumentCatalog(Some(path)) => {
                    let mutations = read_native_mutations(path)?;
                    let mut bookmarks = mutations.bookmarks.ok_or("Missing bookmarks")?;
                    outline::names::resolve_bookmark_source_targets(source, &mut bookmarks.items)?;
                    serde_json::json!({"bookmarks": bookmarks.items})
                }
                _ => read_pdf_document_catalog(source),
            };
            return serde_json::to_writer(std::io::stdout().lock(), &catalog).map_err(Into::into);
        }
        Operation::PageGeometry { page_number } => {
            return write_page_geometry(
                &config.input_path,
                *page_number,
                &mut std::io::stdout().lock(),
            )
        }
        Operation::OcrTextVisibility {
            pages_file,
            with_evb_ocr_text,
            strip_evb_ocr_increment,
        } => {
            let pages = read_pages_file(pages_file)
                .map_err(|error| reclassify_domain_error(error, NativeErrorCode::InvalidRequest))?;
            if *strip_evb_ocr_increment {
                return crate::ocr_layer::visibility::write_evb_ocr_strip_increment(
                    &config.input_path,
                    &pages,
                    &mut std::io::stdout().lock(),
                );
            }
            return write_ocr_text_visibility(
                &config.input_path,
                &pages,
                *with_evb_ocr_text,
                &mut std::io::stdout().lock(),
            );
        }
        Operation::ClassifyPageImages { pages_file } => {
            let pages = pages_file
                .as_deref()
                .map(read_pages_file)
                .transpose()
                .map_err(|error| reclassify_domain_error(error, NativeErrorCode::InvalidRequest))?;
            return write_classify_page_images_path(
                &config.input_path,
                pages.as_deref(),
                &mut std::io::stdout().lock(),
            );
        }
        _ => {}
    }
    let output_path = config
        .output_path
        .as_deref()
        .ok_or("Missing --output value")?;

    match &config.operation {
        Operation::PageStructure { command, sources } => {
            let pages = match command {
                PageStructureCommand::Delete(file)
                | PageStructureCommand::Extract(file)
                | PageStructureCommand::Reorder(file) => {
                    read_page_sequence_file(file).map_err(|error| {
                        reclassify_domain_error(error, NativeErrorCode::InvalidRequest)
                    })?
                }
                _ => Vec::new(),
            };
            let edit = match command {
                PageStructureCommand::Delete(_) => PageStructureEdit::Delete(&pages),
                PageStructureCommand::Extract(_) => PageStructureEdit::Extract(&pages),
                PageStructureCommand::Reorder(_) => PageStructureEdit::Reorder(&pages),
                PageStructureCommand::Insert { after_page } => PageStructureEdit::Insert {
                    after_page: *after_page,
                },
                PageStructureCommand::Merge => PageStructureEdit::Merge,
            };
            let inputs = std::iter::once(config.input_path.clone())
                .chain(sources.iter().cloned())
                .collect::<Vec<_>>();
            return write_page_structure_path(edit, &inputs, output_path);
        }
        Operation::TextBoxAppearance { metadata_file } => {
            use evb_native_support::output::AtomicOutput;
            let bytes = read_file_bounded(
                &config.input_path,
                MAX_TEXT_BOX_APPEARANCE_REQUEST_BYTES,
                "text box appearance request",
            )?;
            let request = parse_text_box_appearance_request(&bytes)?;
            let result = build_text_box_appearance_pdf(request)?;
            let mut pdf = AtomicOutput::create(output_path)?;
            pdf.file_mut()?.write_all(&result.data)?;
            let mut metadata = AtomicOutput::create(metadata_file)?;
            serde_json::to_writer(metadata.file_mut()?, &result.metadata)?;
            metadata.publish()?;
            pdf.publish()?;
            return Ok(());
        }
        Operation::Crop {
            pages_file,
            margins,
        } => {
            let pages = read_pages_file(pages_file)
                .map_err(|error| reclassify_domain_error(error, NativeErrorCode::InvalidRequest))?;
            return write_crop_pages_path(&config.input_path, output_path, &pages, *margins);
        }
        Operation::PrintLayout {
            view_mode,
            orientation,
        } => {
            let report =
                write_print_layout_path(&config.input_path, output_path, *view_mode, *orientation)?;
            println!("{}", serde_json::to_string(&report)?);
            return Ok(());
        }
        Operation::RemoveCrop { pages_file } => {
            let pages = read_pages_file(pages_file)
                .map_err(|error| reclassify_domain_error(error, NativeErrorCode::InvalidRequest))?;
            return write_remove_crop_pages_path(&config.input_path, output_path, &pages);
        }
        Operation::RepairPageTree => {
            return write_repair_page_tree_path(&config.input_path, output_path);
        }
        Operation::SplitPages { instructions_file } => {
            let instructions = read_split_pages_file(instructions_file)
                .map_err(|error| reclassify_domain_error(error, NativeErrorCode::InvalidRequest))?;
            return write_split_pages_path(&config.input_path, output_path, &instructions);
        }
        Operation::OverlayText {
            source_path,
            instructions_file,
        } => {
            let instructions = read_text_layer_file(instructions_file)
                .map_err(|error| reclassify_domain_error(error, NativeErrorCode::InvalidRequest))?;
            return write_overlay_text_layers_path(
                &config.input_path,
                source_path,
                output_path,
                &instructions,
            );
        }
        Operation::ReplacePageImages { instructions_file } => {
            let instructions = read_replace_page_images_file(instructions_file)
                .map_err(|error| reclassify_domain_error(error, NativeErrorCode::InvalidRequest))?;
            return write_replace_page_images_path(&config.input_path, output_path, &instructions);
        }
        Operation::RecompressImages { instructions_file } => {
            let instructions = read_recompress_images_file(instructions_file)
                .map_err(|error| reclassify_domain_error(error, NativeErrorCode::InvalidRequest))?;
            return write_recompress_images_path(&config.input_path, output_path, &instructions);
        }
        Operation::OcrTextLayer { instructions_file } => {
            let instructions = read_ocr_text_layer_file(instructions_file)
                .map_err(|error| reclassify_domain_error(error, NativeErrorCode::InvalidRequest))?;
            return write_ocr_text_layer_path(&config.input_path, output_path, &instructions);
        }
        Operation::AnnotationNameIndex => {
            return write_annotation_name_index_path(&config.input_path, output_path)
        }
        Operation::EmbeddedShapeIndex => {
            return write_embedded_shape_index_path(&config.input_path, output_path)
        }
        Operation::ParseAnnotations {
            modified_at,
            pages_file,
        } => {
            let pages = pages_file
                .as_deref()
                .map(read_pages_file)
                .transpose()
                .map_err(|error| reclassify_domain_error(error, NativeErrorCode::InvalidRequest))?;
            return write_annotation_parse_path(
                &config.input_path,
                output_path,
                modified_at,
                pages.as_deref(),
            );
        }
        Operation::PageSizes { metadata_only } => {
            return write_page_sizes_path(&config.input_path, output_path, *metadata_only)
        }
        Operation::Decrypt { password_file } => {
            return write_decrypted_pdf_path(
                &config.input_path,
                output_path,
                password_file.as_deref(),
            );
        }
        _ => {}
    }

    let identity_bindings_path = match &config.operation {
        Operation::SaveMutations {
            identity_bindings_file,
            ..
        } => identity_bindings_file.as_deref(),
        _ => None,
    };
    let appended = read_append_mutations(&config.operation)
        .map_err(|error| reclassify_domain_error(error, NativeErrorCode::InvalidRequest))?;
    if let Some((mut mutations, modified_at)) = appended {
        hydrate_save_original_appearance_source(&config, &mut mutations)?;
        let append_in_place = match &config.operation {
            Operation::SaveMutations {
                append_in_place, ..
            } => *append_in_place,
            _ => false,
        };
        if append_in_place {
            return append_native_mutations_in_place(
                &config.input_path,
                output_path,
                &mutations,
                modified_at,
                identity_bindings_path,
            );
        }
        return append_native_mutations_path(
            &config.input_path,
            output_path,
            &mutations,
            modified_at,
            identity_bindings_path,
        );
    }

    if let Some((mut mutations, modified_at)) = read_non_append_mutations(&config.operation)
        .map_err(|error| reclassify_domain_error(error, NativeErrorCode::InvalidRequest))?
    {
        hydrate_save_original_appearance_source(&config, &mut mutations)?;
        return write_native_mutations_path(
            &config.input_path,
            output_path,
            &mutations,
            modified_at,
            identity_bindings_path,
        );
    }

    unreachable!("all PDF page operations must be dispatched before this point")
}

pub(crate) fn classify_pdf_load_error(error: Box<dyn Error>, context: &str) -> Box<dyn Error> {
    if error.downcast_ref::<NativeError>().is_some() {
        error
    } else {
        domain_error(NativeErrorCode::CorruptXref, format!("{context}: {error}"))
    }
}

/// `save-mutations` is the only note-writing command, so the append path reads
/// the same payload that the non-append path reads.
pub(crate) fn read_append_mutations(
    operation: &Operation,
) -> Result<Option<(NativeMutationsFile, &str)>> {
    let mutations = match operation {
        Operation::SaveMutations {
            mutations_file,
            modified_at,
            append: true,
            ..
        } => (read_native_mutations(mutations_file)?, modified_at.as_str()),
        _ => return Ok(None),
    };
    Ok(Some(mutations))
}

pub(crate) fn read_non_append_mutations(
    operation: &Operation,
) -> Result<Option<(NativeMutationsFile, &str)>> {
    let mutations = match operation {
        Operation::SaveMutations {
            mutations_file,
            modified_at,
            append: false,
            ..
        } => (read_native_mutations(mutations_file)?, modified_at.as_str()),
        _ => return Ok(None),
    };
    Ok(Some(mutations))
}

fn hydrate_save_original_appearance_source(
    config: &Config,
    mutations: &mut NativeMutationsFile,
) -> Result<()> {
    let needs_source = mutations.text_boxes.iter().any(|editor| {
        editor
            .original_appearance
            .as_ref()
            .is_some_and(|a| a.source_annotation_id.is_some())
    });
    if !needs_source {
        return Ok(());
    }
    let Operation::SaveMutations {
        source_path: Some(path),
        ..
    } = &config.operation
    else {
        return Err("Original appearance requires --source with its immutable PDF".into());
    };
    hydrate_text_box_original_appearances_from_source(mutations, SourcePdf::open_path(path)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_decrypt_request_with_an_optional_password_file() {
        let config = parse_args(
            [
                "decrypt",
                "--input",
                "encrypted.pdf",
                "--output",
                "decrypted.pdf",
                "--password-file",
                "password.txt",
            ]
            .into_iter()
            .map(String::from),
        )
        .unwrap();

        assert!(matches!(
            config.operation,
            Operation::Decrypt {
                password_file: Some(_)
            }
        ));
        assert_eq!(config.input_path, PathBuf::from("encrypted.pdf"));
        assert_eq!(config.output_path, Some(PathBuf::from("decrypted.pdf")));
    }

    #[test]
    fn rejects_the_password_file_flag_outside_decrypt() {
        let error = parse_args(
            [
                "page-sizes",
                "--input",
                "input.pdf",
                "--output",
                "sizes.json",
                "--password-file",
                "password.txt",
            ]
            .into_iter()
            .map(String::from),
        )
        .err()
        .expect("password file outside decrypt should be rejected")
        .to_string();

        assert!(error.contains("--password-file is only valid for decrypt"));
    }

    #[test]
    fn parses_page_geometry_request() {
        let config = parse_args(
            ["page-geometry", "--input", "input.pdf", "--page", "7"]
                .into_iter()
                .map(String::from),
        )
        .unwrap();

        assert!(matches!(
            config.operation,
            Operation::PageGeometry { page_number: 7 }
        ));
        assert_eq!(config.input_path, PathBuf::from("input.pdf"));
        assert_eq!(config.output_path, None);
    }

    #[test]
    fn rejects_page_zero_for_page_geometry() {
        let error = parse_args(
            [
                "page-geometry",
                "--input",
                "input.pdf",
                "--output",
                "geometry.json",
                "--page",
                "0",
            ]
            .into_iter()
            .map(String::from),
        )
        .err()
        .expect("page zero should be rejected")
        .to_string();

        assert!(error.contains("Page number must be positive"));
    }

    #[test]
    fn parses_private_staged_append_mode() {
        let config = parse_args(
            [
                "save-mutations",
                "--input",
                "staged.pdf",
                "--output",
                "staged.pdf",
                "--mutations-file",
                "mutations.json",
                "--modified-at",
                "D:20260829120000Z",
                "--append",
                "--append-in-place",
            ]
            .into_iter()
            .map(String::from),
        )
        .unwrap();

        assert!(matches!(
            config.operation,
            Operation::SaveMutations {
                append: true,
                append_in_place: true,
                ..
            }
        ));
    }

    #[test]
    fn rejects_private_staged_append_without_append_mode() {
        let error = parse_args(
            [
                "save-mutations",
                "--input",
                "staged.pdf",
                "--output",
                "staged.pdf",
                "--mutations-file",
                "mutations.json",
                "--modified-at",
                "D:20260829120000Z",
                "--append-in-place",
            ]
            .into_iter()
            .map(String::from),
        )
        .err()
        .expect("private staged mode without append should be rejected")
        .to_string();

        assert!(error.contains("requires --append"));
    }

    #[test]
    fn parses_annotation_parse_request_with_modified_at() {
        let config = parse_args(
            [
                "parse-annotations",
                "--input",
                "input.pdf",
                "--output",
                "annotations.jsonl",
                "--modified-at",
                "D:20260830130000Z",
            ]
            .into_iter()
            .map(String::from),
        )
        .unwrap();

        assert!(matches!(
            config.operation,
            Operation::ParseAnnotations { ref modified_at, pages_file: None }
                if modified_at == "D:20260830130000Z"
        ));
    }

    #[test]
    fn annotation_parse_requires_modified_at() {
        let error = parse_args(
            [
                "parse-annotations",
                "--input",
                "input.pdf",
                "--output",
                "annotations.jsonl",
            ]
            .into_iter()
            .map(String::from),
        )
        .err()
        .expect("annotation parse should require its deterministic identity timestamp")
        .to_string();

        assert!(error.contains("Missing --modified-at value"));
    }
}
