//! PDF edits and reads over immutable inputs and a private, readable stage.
use super::*;
use crate::wasm_abi::*;
use std::{
    cell::{Cell, RefCell},
    io,
    rc::Rc,
};
use FileOperation::*;

const MAX_CACHED_VISIBILITY_SESSIONS: usize = 4;

/// Operations that take positionally readable sources and an optional sink.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub enum FileOperation {
    TextBoxAppearance,
    SaveMutations,
    SaveMutationsReported,
    OcrTextLayer,
    ParseAnnotationsToSink,
    AnnotationNameIndex,
    ReadPageSizesSidecar,
    DecryptFile,
    RecompressImagesFile,
    ReplacePageImagesFile,
    SplitPagesFile,
    OverlayTextFile,
    PrintLayoutFile,
    EmbeddedShapeIndex,
    CropFile,
    RemoveCropFile,
    RepairPageTreeFile,
    ExtractMrcLayerFile,
    RenderScanCleanupRasterFile,
    ReadPageDisplayList,
    DecodePageImageFile,
    ReadViewerData,
    ReadViewerSlice,
    #[cfg(any(not(target_family = "wasm"), feature = "optimization"))]
    RenderPageTile,
    ExtractMrcDecodedFile,
    GetPageGeometry,
    ReadCatalog,
    Conformance,
    OcrTextVisibility,
    ReadPageSizes,
    AppendAdmission,
    InspectScanCleanupPdfFile,
    ClassifyPageImages,
    InspectPdfOptimize,
    Sha256SourceFile,
    #[serde(skip)]
    VerifyWritten,
    DeletePages,
    ExtractPages,
    ReorderPages,
    InsertPages,
    MergePages,
}

impl TryFrom<u32> for FileOperation {
    type Error = Box<dyn Error>;

    fn try_from(operation: u32) -> Result<Self> {
        Ok(match operation {
            OP_SAVE_MUTATIONS => Self::SaveMutations,
            OP_SAVE_MUTATIONS_REPORTED => Self::SaveMutationsReported,
            OP_OCR_TEXT_LAYER => Self::OcrTextLayer,
            OP_PARSE_ANNOTATIONS_TO_SINK => Self::ParseAnnotationsToSink,
            OP_ANNOTATION_NAME_INDEX => Self::AnnotationNameIndex,
            OP_READ_PAGE_SIZES_SIDECAR => Self::ReadPageSizesSidecar,
            OP_DECRYPT_FILE => Self::DecryptFile,
            OP_RECOMPRESS_IMAGES_FILE => Self::RecompressImagesFile,
            OP_REPLACE_PAGE_IMAGES_FILE => Self::ReplacePageImagesFile,
            OP_SPLIT_PAGES_FILE => Self::SplitPagesFile,
            OP_OVERLAY_TEXT_FILE => Self::OverlayTextFile,
            OP_PRINT_LAYOUT_FILE => Self::PrintLayoutFile,
            OP_EMBEDDED_SHAPE_INDEX => Self::EmbeddedShapeIndex,
            OP_CROP_FILE => Self::CropFile,
            OP_REMOVE_CROP_FILE => Self::RemoveCropFile,
            OP_REPAIR_PAGE_TREE_FILE => Self::RepairPageTreeFile,
            OP_EXTRACT_MRC_LAYER_FILE => Self::ExtractMrcLayerFile,
            OP_READ_PAGE_DISPLAY_LIST => Self::ReadPageDisplayList,
            OP_DECODE_PAGE_IMAGE_FILE => Self::DecodePageImageFile,
            OP_READ_VIEWER_DATA => Self::ReadViewerData,
            OP_READ_VIEWER_SLICE => Self::ReadViewerSlice,
            OP_RENDER_SCAN_CLEANUP_RASTER_FILE => Self::RenderScanCleanupRasterFile,
            OP_EXTRACT_MRC_DECODED_FILE => Self::ExtractMrcDecodedFile,
            OP_GET_PAGE_GEOMETRY => Self::GetPageGeometry,
            OP_READ_CATALOG => Self::ReadCatalog,
            OP_CONFORMANCE => Self::Conformance,
            OP_OCR_TEXT_VISIBILITY => Self::OcrTextVisibility,
            OP_READ_PAGE_SIZES => Self::ReadPageSizes,
            OP_APPEND_ADMISSION => Self::AppendAdmission,
            OP_INSPECT_SCAN_CLEANUP_PDF_FILE => Self::InspectScanCleanupPdfFile,
            OP_CLASSIFY_PAGE_IMAGES => Self::ClassifyPageImages,
            OP_INSPECT_PDF_OPTIMIZE => Self::InspectPdfOptimize,
            OP_SHA256_SOURCE_FILE => Self::Sha256SourceFile,
            OP_VERIFY_WRITTEN => Self::VerifyWritten,
            OP_DELETE_PAGES => Self::DeletePages,
            OP_EXTRACT_PAGES => Self::ExtractPages,
            OP_REORDER_PAGES => Self::ReorderPages,
            OP_INSERT_PAGES => Self::InsertPages,
            OP_MERGE_PAGES => Self::MergePages,
            _ => return Err(format!("Page operation {operation} takes no file framing").into()),
        })
    }
}

/// A file-backed operation, decoded from the ABI or supplied by a Rust caller.
/// The payload is the operation's existing wire payload (for example JSON
/// instructions or password bytes). Page numbers are one-based.
pub struct FileRequest<'a> {
    pub operation: FileOperation,
    pub source_count: u32,
    pub after_page: u32,
    pub pages: &'a [u32],
    pub payload: &'a [u8],
}

/// Positional file I/O for the shared file request executor. Sources remain
/// readable for the duration of a session, including page-copy verification.
pub trait FileRequestIo: Clone {
    fn source_len(&self, source: u32) -> io::Result<u64>;
    fn source_read(&self, source: u32, offset: u64, buffer: &mut [u8]) -> io::Result<()>;

    /// Copy a range if the host can do it directly. Other hosts can let the
    /// reader stream the range through the supplied writer.
    fn source_copy(&self, source: u32, offset: u64, len: u64, at: u64) -> io::Result<bool>;

    fn sink_write(&self, offset: u64, buffer: &[u8]) -> io::Result<()>;
    fn sink_read(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()>;
}

struct HostSource<H> {
    index: u32,
    host: H,
    sink_len: Rc<Cell<u64>>,
    copy_to_host_sink: bool,
}

impl<H: FileRequestIo> ByteSource for HostSource<H> {
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        self.host.source_read(self.index, offset, buffer)
    }

    fn copy_range(&self, mut offset: u64, mut len: u64, output: &mut impl Write) -> io::Result<()> {
        output.flush()?;
        let at = self.sink_len.get();
        if self.copy_to_host_sink && self.host.source_copy(self.index, offset, len, at)? {
            self.sink_len.set(at + len);
            return Ok(());
        }
        let mut buffer = vec![0; len.min(1 << 20) as usize];
        while len > 0 {
            let count = len.min(buffer.len() as u64) as usize;
            self.read_at(offset, &mut buffer[..count])?;
            output.write_all(&buffer[..count])?;
            offset += count as u64;
            len -= count as u64;
        }
        Ok(())
    }
}

struct HostSink<'a, H> {
    host: &'a H,
    len: &'a Cell<u64>,
}

impl<H: FileRequestIo> Write for HostSink<'_, H> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let at = self.len.get();
        self.host.sink_write(at, buffer)?;
        self.len.set(at + buffer.len() as u64);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<H: FileRequestIo> ByteSource for HostSink<'_, H> {
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        self.host.sink_read(offset, buffer)
    }

    fn copy_range(&self, _offset: u64, _len: u64, _output: &mut impl Write) -> io::Result<()> {
        Err(io::Error::other("The output is not copied from"))
    }
}

type PendingVerification<H> = (Vec<SourcePdf<HostSource<H>>>, PageSubset);

/// Owns request state for one host, including bounded read sessions and an
/// optional page edit awaiting verification after the host copies its ranges.
pub struct FileRequestRunner<H> {
    host: H,
    sink_len: Rc<Cell<u64>>,
    written: RefCell<Option<PendingVerification<H>>>,
    visibility_sessions: RefCell<Vec<(u32, OcrTextVisibilitySession<HostSource<H>>)>>,
    scan_cleanup_sessions: RefCell<Vec<(u32, ScanCleanupSourceSession<HostSource<H>>)>>,
    viewer_sessions: RefCell<Vec<(u32, ViewerSourceSession<HostSource<H>>)>>,
}

impl<H: FileRequestIo> FileRequestRunner<H> {
    pub fn new(host: H) -> Self {
        Self {
            host,
            sink_len: Rc::new(Cell::new(0)),
            written: RefCell::new(None),
            visibility_sessions: RefCell::new(Vec::new()),
            scan_cleanup_sessions: RefCell::new(Vec::new()),
            viewer_sessions: RefCell::new(Vec::new()),
        }
    }

    fn source(&self, index: u32) -> HostSource<H> {
        HostSource {
            index,
            host: self.host.clone(),
            sink_len: Rc::clone(&self.sink_len),
            copy_to_host_sink: true,
        }
    }

    fn sink(&self) -> HostSink<'_, H> {
        HostSink {
            host: &self.host,
            len: &self.sink_len,
        }
    }

    fn source_len(&self, index: u32) -> Result<u64> {
        self.host.source_len(index).map_err(io_domain_error)
    }

    pub fn execute(&self, request: FileRequest<'_>) -> Result<FileReport> {
        let FileRequest {
            operation,
            source_count,
            after_page,
            pages,
            payload: tail,
        } = request;
        let written = self.written.take();
        if operation != VerifyWritten {
            self.sink_len.set(0);
        }
        match operation {
            TextBoxAppearance => {
                if source_count != 0 || !pages.is_empty() {
                    return Err("Text box appearance takes only its JSON request".into());
                }
                let request = parse_text_box_appearance_request(tail)?;
                let result = build_text_box_appearance_pdf(request)?;
                self.sink()
                    .write_all(&result.data)
                    .map_err(io_domain_error)?;
                return Ok(FileReport {
                    page_count: 1,
                    data: serde_json::to_vec(&result.metadata)?,
                });
            }
            SaveMutations => return self.save_mutations(after_page, tail, source_count, false),
            SaveMutationsReported => {
                return self.save_mutations(after_page, tail, source_count, true)
            }
            OcrTextLayer => return self.ocr_text_layer(after_page, tail, source_count),
            ParseAnnotationsToSink => {
                return self.parse_annotations_to_sink(pages, tail, source_count)
            }
            AnnotationNameIndex => {
                return self.annotation_name_index_to_sink(pages, tail, source_count)
            }
            ReadPageSizesSidecar => {
                return self.read_page_sizes_sidecar_to_sink(
                    after_page != 0,
                    pages,
                    tail,
                    source_count,
                )
            }
            DecryptFile => return self.decrypt_file(pages, tail, source_count),
            RecompressImagesFile => return self.recompress_images_file(pages, tail, source_count),
            ReplacePageImagesFile => {
                return self.replace_page_images_file(pages, tail, source_count)
            }
            SplitPagesFile => return self.split_pages_file(pages, tail, source_count),
            OverlayTextFile => return self.overlay_text_file(pages, tail, source_count),
            PrintLayoutFile => return self.print_layout_file(pages, tail, source_count),
            EmbeddedShapeIndex => {
                return self.embedded_shape_index_to_sink(pages, tail, source_count)
            }
            CropFile => return self.crop_file(after_page != 0, pages, tail, source_count),
            RemoveCropFile => return self.remove_crop_file(pages, tail, source_count),
            RepairPageTreeFile => return self.repair_page_tree_file(pages, tail, source_count),
            ExtractMrcLayerFile => return self.extract_mrc_layer_file(pages, tail, source_count),
            RenderScanCleanupRasterFile => {
                return self.render_scan_cleanup_raster_file(after_page, pages, tail, source_count)
            }
            #[cfg(any(not(target_family = "wasm"), feature = "optimization"))]
            RenderPageTile => {
                use evb_pdf_tile::{SinglePageSlice, TileBackground};

                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Tile<'a> {
                    width: u32,
                    height: u32,
                    opaque: bool,
                    matrix: [f64; 6],
                    #[serde(borrow)]
                    slice: &'a serde_json::value::RawValue,
                }
                let [page] = pages else {
                    return Err("A tile needs one page".into());
                };
                if source_count != 1 || *page == 0 {
                    return Err("A tile needs a single PDF and a one-based page".into());
                }
                let tile: Tile<'_> = serde_json::from_slice(tail)?;
                let mut session =
                    ViewerSourceSession::request(self.source(0), self.source_len(0)?)?;
                let slice = pdf_source::viewer::evb_read_viewer_slice_with_prefix(
                    &mut session,
                    *page,
                    tile.slice.get().as_bytes(),
                    0,
                )?;
                let background = if tile.opaque {
                    TileBackground::OpaqueWhite
                } else {
                    TileBackground::Transparent
                };
                let pixels = SinglePageSlice::open(slice)?.render_tile(
                    tile.width,
                    tile.height,
                    background,
                    tile.matrix,
                )?;
                self.sink().write_all(&pixels).map_err(io_domain_error)?;
                return Ok(written_response(1));
            }
            DecodePageImageFile => {
                return self.decode_page_image_file(after_page, pages, tail, source_count)
            }
            ExtractMrcDecodedFile => {
                return self.extract_mrc_decoded_file(after_page, pages, tail, source_count)
            }
            GetPageGeometry
            | ReadCatalog
            | Conformance
            | OcrTextVisibility
            | ReadPageSizes
            | AppendAdmission
            | ReadPageDisplayList
            | ReadViewerData
            | ReadViewerSlice
            | InspectScanCleanupPdfFile
            | ClassifyPageImages
            | InspectPdfOptimize
            | Sha256SourceFile => {
                return self.read_source(operation, after_page, pages, tail, source_count)
            }
            _ if !tail.is_empty() => return Err("Unexpected PDF operation payload".into()),
            _ => {}
        }
        let edit = match operation {
            VerifyWritten => {
                let (sources, subset) =
                    written.ok_or("No page-structure output awaits verification")?;
                subset.verify(&sources, &self.sink(), self.sink_len.get())?;
                return Ok(written_response(subset.page_count));
            }
            DeletePages => PageStructureEdit::Delete(pages),
            ExtractPages => PageStructureEdit::Extract(pages),
            ReorderPages => PageStructureEdit::Reorder(pages),
            InsertPages => PageStructureEdit::Insert { after_page },
            MergePages => PageStructureEdit::Merge,
            _ => return Err("Operation takes no page structure edit".into()),
        };
        let sources = open_page_structure_sources(
            (0..source_count).map(|index| Ok((self.source(index), self.source_len(index)?))),
        )?;
        let subset = edit_page_structure(edit, &sources)?;
        self.sink_len.set(0);
        subset
            .write(&sources, io::BufWriter::with_capacity(1 << 20, self.sink()))?
            .into_inner()
            .map_err(|error| io_domain_error(error.into_error()))?;
        let response = written_response(subset.page_count);
        self.written.replace(Some((sources, subset)));
        Ok(response)
    }

    /// Reads source 0, the one source a read takes (or closes a cached visibility session).
    fn read_source(
        &self,
        operation: FileOperation,
        after_page: u32,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if operation == OcrTextVisibility
            && after_page != 0
            && source_count == 0
            && pages.is_empty()
            && tail == b"close"
        {
            with_sessions(&self.visibility_sessions, |sessions| {
                sessions.borrow_mut().retain(|(id, _)| *id != after_page);
            });
            return FileReport::json(b"{}".to_vec());
        }
        if operation == InspectScanCleanupPdfFile
            && after_page != 0
            && source_count == 0
            && pages.is_empty()
            && tail == b"close"
        {
            with_sessions(&self.scan_cleanup_sessions, |sessions| {
                sessions.borrow_mut().retain(|(id, _)| *id != after_page);
            });
            return FileReport::json(b"{}".to_vec());
        }
        // Viewer reads name their host session in `after_page`: zero reads
        // statelessly, and `close` with no source ends the session.
        if operation == ReadViewerData
            && after_page != 0
            && source_count == 0
            && pages.is_empty()
            && tail == b"close"
        {
            with_sessions(&self.viewer_sessions, |sessions| {
                sessions.borrow_mut().retain(|(id, _)| *id != after_page);
            });
            return FileReport::json(b"{}".to_vec());
        }
        let valid_shape = source_count == 1
            && match operation {
                OcrTextVisibility | InspectScanCleanupPdfFile => true,
                ClassifyPageImages => tail.is_empty(),
                ReadCatalog => pages.is_empty(),
                ReadViewerSlice => pages.len() == 1 && pages[0] != 0 && !tail.is_empty(),
                ReadViewerData => pages.is_empty() && !tail.is_empty(),
                GetPageGeometry => pages.len() == 1 && tail.is_empty(),
                ReadPageDisplayList => pages.len() == 1 && pages[0] != 0 && tail.is_empty(),
                _ => pages.is_empty() && tail.is_empty(),
            };
        if !valid_shape {
            return Err("A read takes one source and no other input".into());
        }
        let len = self.source_len(0)?;
        match operation {
            ReadViewerSlice => {
                let bytes = self.with_viewer_session(after_page, len, |session| {
                    pdf_source::viewer::evb_read_viewer_slice_with_prefix(
                        session, pages[0], tail, 0,
                    )
                })?;
                self.sink().write_all(&bytes).map_err(io_domain_error)?;
                Ok(written_response(1))
            }
            ReadViewerData => {
                FileReport::json(self.with_viewer_session(after_page, len, |session| {
                    pdf_source::viewer::evb_read_viewer_data(session, tail)
                })?)
            }
            ReadPageDisplayList => {
                FileReport::json(self.with_viewer_session(after_page, len, |session| {
                    pdf_source::viewer::evb_read_page_display_list(session, pages[0])
                })?)
            }
            GetPageGeometry => FileReport::json(serde_json::to_vec(
                &get_page_geometry_from_source(self.source(0), len, pages[0])?,
            )?),
            ReadPageSizes => FileReport::json(read_page_geometry_table(self.source(0), len)?),
            AppendAdmission => {
                let admission = if after_page == 0 {
                    append_admission_of_source(self.source(0), len)?
                } else {
                    append_admission_of_source_desktop(self.source(0), len)?
                };
                FileReport::json(serde_json::to_vec(&append_admission_json(admission))?)
            }
            ReadCatalog => {
                let source =
                    &SourcePdf::open_for_catalog_with_open_action(self.source(0), len)?.document;
                let catalog = if tail.is_empty() {
                    read_pdf_document_catalog_with_opening_page(source)
                } else {
                    let mutations: NativeMutationsFile =
                        parse_json_sidecar_bytes(tail, "native mutations")?;
                    let mut bookmarks = mutations.bookmarks.ok_or("Missing bookmarks")?;
                    outline::names::resolve_bookmark_source_targets(source, &mut bookmarks.items)?;
                    serde_json::json!({ "bookmarks": bookmarks.items })
                };
                FileReport::json(serde_json::to_vec(&catalog)?)
            }
            Conformance => {
                const CONFORMANCE_FLAG_STRICT: u32 = 1 << 0;
                const CONFORMANCE_FLAG_WITH_MARKERS: u32 = 1 << 1;
                const CONFORMANCE_FLAG_MARKERS_ONLY: u32 = 1 << 2;
                const ALL_CONFORMANCE_FLAGS: u32 = CONFORMANCE_FLAG_STRICT
                    | CONFORMANCE_FLAG_WITH_MARKERS
                    | CONFORMANCE_FLAG_MARKERS_ONLY;
                if after_page & !ALL_CONFORMANCE_FLAGS != 0 {
                    return Err("Invalid pdf-conformance flags".into());
                }
                let strict = (after_page & CONFORMANCE_FLAG_STRICT) != 0;
                let with_markers = (after_page & CONFORMANCE_FLAG_WITH_MARKERS) != 0;
                let markers_only = (after_page & CONFORMANCE_FLAG_MARKERS_ONLY) != 0;
                if markers_only && (strict || with_markers) {
                    return Err(
                    "pdf-conformance --markers-only cannot be combined with --strict or --with-markers"
                        .into(),
                );
                }
                let payload = if markers_only {
                    serde_json::to_vec(&scan_pdf_marker_evidence(&self.source(0), len, false)?)?
                } else {
                    serde_json::to_vec(&pdf_conformance_facts_from_source(
                        &self.source(0),
                        len,
                        strict,
                    )?)?
                };
                FileReport::json(payload)
            }
            InspectScanCleanupPdfFile => {
                let page_range = if tail.is_empty() {
                    None
                } else {
                    let spec = std::str::from_utf8(tail)
                        .ok()
                        .and_then(|value| value.strip_prefix("range:"))
                        .and_then(|value| value.split_once(':'))
                        .and_then(|(first, last)| {
                            Some((first.parse::<u32>().ok()?, last.parse::<u32>().ok()?))
                        })
                        .filter(|(first, last)| *first >= 1 && *last >= *first)
                        .ok_or_else(|| {
                            domain_error(
                                NativeErrorCode::InvalidRequest,
                                "Invalid inspectScanCleanupPdfFile tail option",
                            )
                        })?;
                    if !pages.is_empty() {
                        return Err(domain_error(
                        NativeErrorCode::InvalidRequest,
                        "inspectScanCleanupPdfFile cannot combine an explicit page list with a page range",
                    ));
                    }
                    Some(spec)
                };
                let run_with_session = |session: &mut ScanCleanupSourceSession<HostSource<H>>| {
                    if let Some((first_page, last_page)) = page_range {
                        inspect_scan_cleanup_pdf_range_session(session, first_page, last_page)
                    } else {
                        inspect_scan_cleanup_pdf_session(session, pages)
                    }
                };
                let report = if after_page == 0 {
                    if let Some((first_page, last_page)) = page_range {
                        let mut session = ScanCleanupSourceSession::open(self.source(0), len)?;
                        inspect_scan_cleanup_pdf_range_session(&mut session, first_page, last_page)?
                    } else {
                        inspect_scan_cleanup_pdf_source(self.source(0), len, pages)?
                    }
                } else {
                    let cached = with_sessions(&self.scan_cleanup_sessions, |sessions| {
                        let mut sessions = sessions.borrow_mut();
                        sessions
                            .iter()
                            .position(|(id, _)| *id == after_page)
                            .map(|index| sessions.remove(index).1)
                    });
                    let mut session = match cached {
                        Some(session) if session.source_len() == len => session,
                        _ => ScanCleanupSourceSession::open(self.source(0), len)?,
                    };
                    let report = run_with_session(&mut session)?;
                    with_sessions(&self.scan_cleanup_sessions, |sessions| {
                        let mut sessions = sessions.borrow_mut();
                        sessions.retain(|(id, _)| *id != after_page);
                        if sessions.len() >= MAX_CACHED_VISIBILITY_SESSIONS {
                            sessions.remove(0);
                        }
                        sessions.push((after_page, session));
                    });
                    report
                };
                FileReport::json(report)
            }
            ClassifyPageImages => {
                if after_page != 0 {
                    return Err("classify-page-images takes no flags".into());
                }
                FileReport::json(classify_page_images_from_source(
                    self.source(0),
                    len,
                    pages,
                )?)
            }
            InspectPdfOptimize => {
                if after_page != 0 {
                    return Err("inspect-pdf-optimize takes no flags".into());
                }
                FileReport::json(inspect_pdf_optimize_from_source(self.source(0), len)?)
            }
            Sha256SourceFile => {
                if after_page != 0 {
                    return Err("sha256-source-file takes no flags".into());
                }
                let sha256 = sha256_source_hex(&self.source(0), len).map_err(io_domain_error)?;
                FileReport::json(serde_json::to_vec(
                    &serde_json::json!({ "sha256": sha256, "byteLength": len }),
                )?)
            }
            _ => {
                let report = with_sessions(&self.visibility_sessions, |sessions| {
                    crate::ocr_layer::visibility::dispatch_ocr_text_visibility_with_cache(
                        self.source(0),
                        len,
                        after_page,
                        pages,
                        tail,
                        sessions,
                        MAX_CACHED_VISIBILITY_SESSIONS,
                    )
                })?;
                FileReport::json(report)
            }
        }
    }

    fn parse_annotations_to_sink(
        &self,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count != 1 {
            return Err("Annotation parse takes one source".into());
        }
        let modified_at = if tail.is_empty() {
            "D:19700101000000Z"
        } else {
            std::str::from_utf8(tail).map_err(|_| "modifiedAt must be UTF-8 text")?
        };
        let len = self.source_len(0)?;
        self.sink_len.set(0);
        let page_slice = if pages.is_empty() { None } else { Some(pages) };
        let page_count = write_annotation_parse_from_source(
            self.source(0),
            len,
            modified_at,
            page_slice,
            |bytes| self.sink().write_all(bytes).map_err(io_domain_error),
        )?;
        Ok(written_response(page_count))
    }

    fn annotation_name_index_to_sink(
        &self,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count != 1 || !pages.is_empty() || !tail.is_empty() {
            return Err("Annotation name index takes one source and no other input".into());
        }
        let len = self.source_len(0)?;
        self.sink_len.set(0);
        let page_count = write_annotation_name_index_to_sink(self.source(0), len, |bytes| {
            self.sink().write_all(bytes).map_err(io_domain_error)
        })?;
        Ok(written_response(page_count))
    }

    fn read_page_sizes_sidecar_to_sink(
        &self,
        metadata_only: bool,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count != 1 || !pages.is_empty() || !tail.is_empty() {
            return Err("Page sizes sidecar takes one source and no other input".into());
        }
        let len = self.source_len(0)?;
        self.sink_len.set(0);
        let page_count =
            write_page_sizes_sidecar_to_sink(self.source(0), len, metadata_only, |bytes| {
                self.sink().write_all(bytes).map_err(io_domain_error)
            })?;
        Ok(written_response(page_count))
    }

    fn decrypt_file(&self, pages: &[u32], tail: &[u8], source_count: u32) -> Result<FileReport> {
        if source_count != 1 || !pages.is_empty() {
            return Err("Decrypt takes one source and optional password bytes".into());
        }
        if tail.len() > MAX_WASM_PASSWORD_BYTES {
            return Err(format!(
                "Page-op WASM password exceeds the {MAX_WASM_PASSWORD_BYTES}-byte ceiling"
            )
            .into());
        }
        let password = if tail.is_empty() {
            None
        } else {
            Some(std::str::from_utf8(tail).map_err(|_| {
                domain_error(
                    NativeErrorCode::InvalidRequest,
                    "PDF password must be UTF-8 text",
                )
            })?)
        };
        let len = self.source_len(0)?;
        self.sink_len.set(0);
        let mut writer = io::BufWriter::with_capacity(1 << 20, self.sink());
        let report = decrypt_source_to_sink(self.source(0), len, password, &mut writer)?;
        writer
            .into_inner()
            .map_err(|error| io_domain_error(error.into_error()))?;
        FileReport::json(serde_json::to_vec(&report)?)
    }

    fn recompress_images_file(
        &self,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count != 1 || !pages.is_empty() {
            return Err("recompress-images takes one source and JSON instructions".into());
        }
        let len = self.source_len(0)?;
        self.sink_len.set(len);
        let (page_count, report) =
            recompress_images_to_source(self.source(0), len, tail, |revision| {
                self.append_to_source_file(len, revision)
            })?;
        let mut response = written_response(page_count);
        response.data.extend(report);
        Ok(response)
    }

    fn replace_page_images_file(
        &self,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count < 1 || !pages.is_empty() {
            return Err("replace-page-images takes a source and JSON instructions".into());
        }
        let len = self.source_len(0)?;
        self.sink_len.set(len);
        let (page_count, report) = replace_page_images_to_source(
            self.source(0),
            len,
            tail,
            |index| {
                let source = u32::try_from(index)
                    .ok()
                    .and_then(|index| index.checked_add(1))
                    .filter(|source| *source < source_count)
                    .ok_or_else(|| {
                        domain_error(
                        NativeErrorCode::InvalidRequest,
                        "replace-page-images names a replacement PDF the request does not carry",
                    )
                    })?;
                let rep_len = self.source_len(source)?;
                if rep_len > MAX_ENCODED_PDF_BYTES as u64 {
                    return Err(domain_error(
                        NativeErrorCode::TooLarge,
                        "Replacement PDF exceeds the byte admission ceiling",
                    ));
                }
                let mut bytes = vec![0; rep_len as usize];
                self.source(source)
                    .read_at(0, &mut bytes)
                    .map_err(io_domain_error)?;
                Ok(bytes)
            },
            |revision| self.append_to_source_file(len, revision),
        )?;
        let mut response = written_response(page_count);
        response.data.extend(report);
        Ok(response)
    }

    fn split_pages_file(
        &self,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count != 1 || !pages.is_empty() {
            return Err("split-pages takes one source and JSON instructions".into());
        }
        let len = self.source_len(0)?;
        self.sink_len.set(0);
        let mut writer = io::BufWriter::with_capacity(1 << 20, self.sink());
        let (page_count, report) =
            split_pages_to_sink(self.source(0), len, tail, &mut writer, |revision| {
                self.append_to_source_file(len, revision)
            })?;
        writer
            .into_inner()
            .map_err(|error| io_domain_error(error.into_error()))?;
        let mut response = written_response(page_count);
        response.data.extend(report);
        Ok(response)
    }

    fn overlay_text_file(
        &self,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count != 2 || !pages.is_empty() {
            return Err(
                "overlay-text takes target and original sources plus JSON instructions".into(),
            );
        }
        let target_len = self.source_len(0)?;
        let orig_len = self.source_len(1)?;
        self.sink_len.set(0);
        let mut writer = io::BufWriter::with_capacity(1 << 20, self.sink());
        let (page_count, report) = overlay_text_to_sink(
            || self.source(0),
            target_len,
            || self.source(1),
            orig_len,
            || self.sink(),
            tail,
            &mut writer,
            |len, revision| self.append_overlay_to_source_file(len, revision),
        )?;
        writer
            .into_inner()
            .map_err(|error| io_domain_error(error.into_error()))?;
        let mut response = written_response(page_count);
        response.data.extend(report);
        Ok(response)
    }

    fn embedded_shape_index_to_sink(
        &self,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count != 1 || !pages.is_empty() || !tail.is_empty() {
            return Err("Embedded shape index takes one source and no other input".into());
        }
        let len = self.source_len(0)?;
        self.sink_len.set(0);
        let page_count = write_embedded_shape_index_to_sink(self.source(0), len, |bytes| {
            self.sink().write_all(bytes).map_err(io_domain_error)
        })?;
        Ok(written_response(page_count))
    }

    fn crop_file(
        &self,
        physical: bool,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count != 1 || pages.is_empty() {
            return Err("crop takes one source and at least one page".into());
        }
        let payload: CropMarginsPayload = parse_json_sidecar_bytes(tail, "crop margins")?;
        let margins = CropMargins {
            physical,
            top: payload.top,
            bottom: payload.bottom,
            left: payload.left,
            right: payload.right,
        };
        let len = self.source_len(0)?;
        let page_count = crop_pages_to_source(self.source(0), len, pages, margins, |revision| {
            self.append_to_source_file(len, revision)
        })?;
        Ok(written_response(page_count))
    }

    fn remove_crop_file(
        &self,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count != 1 || pages.is_empty() || !tail.is_empty() {
            return Err("remove-crop takes one source and at least one page".into());
        }
        let len = self.source_len(0)?;
        let page_count =
            remove_crop_from_pages_to_source(self.source(0), len, pages, |revision| {
                self.append_to_source_file(len, revision)
            })?;
        Ok(written_response(page_count))
    }

    fn repair_page_tree_file(
        &self,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count != 1 || !pages.is_empty() || !tail.is_empty() {
            return Err("repair-page-tree takes one source and no other input".into());
        }
        let len = self.source_len(0)?;
        let page_count = repair_page_tree_to_source(self.source(0), len, |revision| {
            self.append_to_source_file(len, revision)
        })?;
        Ok(written_response(page_count))
    }

    /// Runs a viewer read through host session `session_id`'s parsed source
    /// state, or through a fresh one when the ID is zero. A failed read drops
    /// the session. The host closes a session when its file changes; at most
    /// `MAX_CACHED_VISIBILITY_SESSIONS` stay open, oldest evicted first.
    fn with_viewer_session<T>(
        &self,
        session_id: u32,
        len: u64,
        read: impl FnOnce(&mut ViewerSourceSession<HostSource<H>>) -> Result<T>,
    ) -> Result<T> {
        // Viewer replies are built in memory; no read copies into the sink.
        let mut input = self.source(0);
        input.copy_to_host_sink = false;
        if session_id == 0 {
            return read(&mut ViewerSourceSession::request(input, len)?);
        }
        let cached = with_sessions(&self.viewer_sessions, |sessions| {
            let mut sessions = sessions.borrow_mut();
            sessions
                .iter()
                .position(|(id, _)| *id == session_id)
                .map(|index| sessions.remove(index).1)
        });
        let mut session = match cached {
            Some(session) if session.source_len() == len => session,
            _ => ViewerSourceSession::persistent(input, len)?,
        };
        let result = read(&mut session)?;
        session.finish_request();
        with_sessions(&self.viewer_sessions, |sessions| {
            let mut sessions = sessions.borrow_mut();
            if sessions.len() >= MAX_CACHED_VISIBILITY_SESSIONS {
                sessions.remove(0);
            }
            sessions.push((session_id, session));
        });
        Ok(result)
    }

    fn with_scan_cleanup_session<T>(
        &self,
        session_id: u32,
        len: u64,
        work: impl FnOnce(&mut ScanCleanupSourceSession<HostSource<H>>) -> Result<T>,
    ) -> Result<T> {
        if session_id == 0 {
            let mut session = ScanCleanupSourceSession::open(self.source(0), len)?;
            return work(&mut session);
        }
        let cached = with_sessions(&self.scan_cleanup_sessions, |sessions| {
            let mut sessions = sessions.borrow_mut();
            sessions
                .iter()
                .position(|(id, _)| *id == session_id)
                .map(|index| sessions.remove(index).1)
        });
        let mut session = match cached {
            Some(session) if session.source_len() == len => session,
            _ => ScanCleanupSourceSession::open(self.source(0), len)?,
        };
        let result = work(&mut session)?;
        with_sessions(&self.scan_cleanup_sessions, |sessions| {
            let mut sessions = sessions.borrow_mut();
            sessions.retain(|(id, _)| *id != session_id);
            if sessions.len() >= MAX_CACHED_VISIBILITY_SESSIONS {
                sessions.remove(0);
            }
            sessions.push((session_id, session));
        });
        Ok(result)
    }

    fn extract_mrc_layer_file(
        &self,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count != 1 || !pages.is_empty() || tail.is_empty() {
            return Err(domain_error(
                NativeErrorCode::InvalidRequest,
                "extract-mrc-layer takes one source and a JSON descriptor",
            ));
        }
        let len = self.source_len(0)?;
        self.sink_len.set(0);
        let outcome = extract_mrc_layer_from_source(self.source(0), len, tail, &mut self.sink())?;
        let written_pages = match &outcome {
            ExtractMrcLayerOutcome::Extracted(_) => 1,
            ExtractMrcLayerOutcome::Unsupported { .. } => 0,
        };
        let mut response = written_response(written_pages);
        response.data.extend(serde_json::to_vec(&outcome)?);
        Ok(response)
    }

    fn render_scan_cleanup_raster_file(
        &self,
        after_page: u32,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count != 1 || !pages.is_empty() || tail.is_empty() {
            return Err(domain_error(
                NativeErrorCode::InvalidRequest,
                "render-scan-cleanup-raster takes one source and a JSON request",
            ));
        }
        let len = self.source_len(0)?;
        self.sink_len.set(0);
        let report = self.with_scan_cleanup_session(after_page, len, |session| {
            render_scan_cleanup_raster_session(session, tail, &mut self.sink())
        })?;
        let written_pages = match &report {
            RenderScanCleanupRasterFileReport::Rendered { .. } => 1,
            RenderScanCleanupRasterFileReport::Unsupported { .. } => 0,
        };
        let mut response = written_response(written_pages);
        response.data.extend(serde_json::to_vec(&report)?);
        Ok(response)
    }

    fn extract_mrc_decoded_file(
        &self,
        after_page: u32,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count != 1 || !pages.is_empty() || tail.is_empty() {
            return Err(domain_error(
                NativeErrorCode::InvalidRequest,
                "extract-mrc-decoded takes one source and a JSON request",
            ));
        }
        let len = self.source_len(0)?;
        self.sink_len.set(0);
        let outcome = self.with_scan_cleanup_session(after_page, len, |session| {
            extract_mrc_decoded_session(session, tail, &mut self.sink())
        })?;
        let written_pages = match &outcome {
            ExtractMrcDecodedOutcome::Extracted(_) => 1,
            ExtractMrcDecodedOutcome::Unsupported { .. }
            | ExtractMrcDecodedOutcome::Failed { .. } => 0,
        };
        let mut response = written_response(written_pages);
        response.data.extend(serde_json::to_vec(&outcome)?);
        Ok(response)
    }

    fn decode_page_image_file(
        &self,
        after_page: u32,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        use crate::viewer_resources::images::DecodePageImageReport;

        if source_count != 1 || !pages.is_empty() || tail.is_empty() {
            return Err(domain_error(
                NativeErrorCode::InvalidRequest,
                "decode-page-image takes one source and a JSON request",
            ));
        }
        let len = self.source_len(0)?;
        self.sink_len.set(0);
        let report = self.with_viewer_session(after_page, len, |session| {
            pdf_source::viewer::evb_decode_page_image(session, tail, &mut self.sink())
        })?;
        let written_pages = match &report {
            DecodePageImageReport::Decoded { .. } => 1,
            DecodePageImageReport::Unsupported { .. } => 0,
        };
        let mut response = written_response(written_pages);
        response.data.extend(serde_json::to_vec(&report)?);
        Ok(response)
    }

    fn print_layout_file(
        &self,
        pages: &[u32],
        tail: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count != 1 {
            return Err("print-layout takes one source".into());
        }
        let len = self.source_len(0)?;
        self.sink_len.set(0);
        let (pages_out, _wrote, report) = print_layout::print_layout_to_source(
            self.source(0),
            len,
            pages,
            tail,
            |revision| self.append_to_source_file(len, revision),
            self.sink(),
        )?;
        let mut response = written_response(pages_out);
        response.data.extend(report);
        Ok(response)
    }

    /// Appends the searchable text layer the JSON instructions in `payload`
    /// describe to source 0, whose file is also the sink, from the serialized
    /// page layers in the sources after it. When `after_page != 0` (desktop),
    /// streams 64-page batches onto `self.sink()` with one shared OCR font cache.
    fn ocr_text_layer(
        &self,
        after_page: u32,
        payload: &[u8],
        source_count: u32,
    ) -> Result<FileReport> {
        if source_count < 2 {
            return Err("An OCR text layer reads its document and at least one page layer".into());
        }
        let len = self.source_len(0)?;
        let read_page = |index: usize| {
            let source = u32::try_from(index)
                .ok()
                .and_then(|index| index.checked_add(1))
                .filter(|source| *source < source_count)
                .ok_or("ocr-text-layer names an OCR page layer the request does not carry")?;
            // An empty or oversized page layer is refused by its length, unread.
            let page_len = self.source_len(source)?;
            if page_len == 0 || page_len > MAX_OCR_PAGE_LAYER_BYTES {
                return Err(ocr_page_layer_length_error(page_len, format!("{index}")));
            }
            let mut bytes = vec![0; page_len as usize];
            self.source(source)
                .read_at(0, &mut bytes)
                .map_err(io_domain_error)?;
            Ok(bytes)
        };
        let page_count = if after_page != 0 {
            ocr_text_layer_to_source_batched(
                self.source(0),
                len,
                payload,
                read_page,
                |len, revision| self.append_to_source_file(len, revision),
            )?
        } else {
            ocr_text_layer_to_source(self.source(0), len, payload, read_page, |revision| {
                self.append_to_source_file(len, revision)
            })?
        };
        Ok(written_response(page_count))
    }

    /// Writes `revision` after the `len` bytes of source 0's file and returns what
    /// the file then holds there. Empty revisions remain a no-op so no-op saves
    /// copy 0 bytes and do not publish a staged file.
    fn append_to_source_file(&self, len: u64, revision: &[u8]) -> Result<Vec<u8>> {
        self.sink_len.set(len);
        self.sink().write_all(revision).map_err(io_domain_error)?;
        let mut written = vec![0; revision.len()];
        if !revision.is_empty() {
            self.sink()
                .read_at(len, &mut written)
                .map_err(io_domain_error)?;
        }
        Ok(written)
    }

    /// Overlay-staging variant of `append_to_source_file`: a 0-byte revision still
    /// invokes `self.sink()::write(&[])` so the host materializes source 0 into the
    /// staging sink before the batched overlay reads it back.
    fn append_overlay_to_source_file(&self, len: u64, revision: &[u8]) -> Result<Vec<u8>> {
        self.sink_len.set(len);
        write_overlay_append_revision_to_sink(&mut self.sink(), len, revision)
    }

    /// Appends the revision a mutation payload makes to source 0, whose file is
    /// also the sink: the bytes it writes past the source's length are the host's
    /// to commit or cut. For `SaveMutations` (`include_delete_effects == false`),
    /// source 1 when given holds original appearances. For `SaveMutationsReported`
    /// (`include_delete_effects == true`), `after_page != 0` means source 1 holds
    /// original appearances, and any additional sources carry placed-image sidecars
    /// referenced by `bytesSourceIndex`.
    fn save_mutations(
        &self,
        after_page: u32,
        payload: &[u8],
        source_count: u32,
        include_delete_effects: bool,
    ) -> Result<FileReport> {
        let (mut mutations, modified_at) = crate::wasm::parse_wasm_mutation_payload(payload)?;
        let has_appearance_source = if include_delete_effects {
            after_page != 0
        } else {
            source_count == 2
        };
        if !include_delete_effects && source_count > 2 {
            return Err("A save reads its document and at most one appearance source".into());
        }
        if source_count < 1 || (has_appearance_source && source_count < 2) {
            return Err("A save requires its document source".into());
        }
        if has_appearance_source {
            hydrate_text_box_original_appearances_from_source(
                &mut mutations,
                SourcePdf::open(self.source(1), self.source_len(1)?)?,
            )?;
        }
        let first_image_source = if has_appearance_source { 2 } else { 1 };
        hydrate_placed_images_from_host_sources(
            &mutations.placed_images,
            |index| {
                if index < first_image_source || index >= source_count {
                    return Err(domain_error(
                        NativeErrorCode::InvalidRequest,
                        "Placed image references an out-of-range host source",
                    ));
                }
                self.source_len(index)
            },
            |index| self.source(index),
        )?;
        let len = self.source_len(0)?;
        let append = append_native_mutations_to_source(
            self.source(0),
            len,
            &mutations,
            &modified_at,
            |revision| self.append_to_source_file(len, revision),
        )?;
        let mut response = written_response(append.page_count);
        if include_delete_effects {
            response.data.extend(serialize_native_save_report(
                &append.identity_bindings,
                append.annotation_delete_effects.as_ref(),
            )?);
        } else {
            response
                .data
                .extend(serde_json::to_vec(&append.identity_bindings)?);
        }
        Ok(response)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CropMarginsPayload {
    top: f64,
    bottom: f64,
    left: f64,
    right: f64,
}

fn with_sessions<T, R>(sessions: &RefCell<T>, f: impl FnOnce(&RefCell<T>) -> R) -> R {
    f(sessions)
}

#[derive(Debug, PartialEq, Eq)]
pub struct FileReport {
    pub page_count: u32,
    /// Operation-specific JSON. Large binary outputs always use the sink.
    pub data: Vec<u8>,
}

impl FileReport {
    fn json(data: Vec<u8>) -> Result<Self> {
        Ok(Self {
            page_count: 0,
            data,
        })
    }
}

fn written_response(page_count: u32) -> FileReport {
    FileReport {
        page_count,
        data: Vec::new(),
    }
}

#[cfg(test)]
#[path = "viewer_session_tests.rs"]
mod viewer_session_tests;
