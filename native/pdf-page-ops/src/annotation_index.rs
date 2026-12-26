use super::*;
#[cfg(test)]
use evb_native_support::output::AtomicOutput;
use serde::Serialize;
#[cfg(test)]
use std::{fs, io::Write, path::Path};

const ANNOTATION_INDEX_FORMAT: &str = "evb-pdf-annotation-name-index";
const ANNOTATION_INDEX_SCHEMA_VERSION: u64 = 1;
const ANNOTATION_INDEX_CHUNK_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AnnotationIndexReference {
    pub(crate) object_number: u64,
    pub(crate) generation_number: u64,
}

impl From<ObjectId> for AnnotationIndexReference {
    fn from(object_id: ObjectId) -> Self {
        Self {
            object_number: u64::from(object_id.0),
            generation_number: u64::from(object_id.1),
        }
    }
}

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AnnotationIndexEntry {
    pub(crate) page_index: u64,
    pub(crate) object_number: u64,
    pub(crate) generation_number: u64,
    pub(crate) subtype: String,
    pub(crate) name: Option<String>,
    pub(crate) popup_ref: Option<AnnotationIndexReference>,
    pub(crate) parent_ref: Option<AnnotationIndexReference>,
}

fn annotation_index_entry(
    page_index: u64,
    object_number: u64,
    generation_number: u64,
    annotation: &Dictionary,
) -> AnnotationIndexEntry {
    AnnotationIndexEntry {
        page_index,
        object_number,
        generation_number,
        subtype: annotation_subtype_text(annotation),
        name: annotation.get(b"NM").ok().and_then(pdf_string_to_text),
        popup_ref: annotation
            .get(b"Popup")
            .ok()
            .and_then(annotation_reference)
            .map(AnnotationIndexReference::from),
        parent_ref: annotation
            .get(b"Parent")
            .ok()
            .and_then(annotation_reference)
            .map(AnnotationIndexReference::from),
    }
}

/// Build the private annotation index sidecar without loading the source path
/// here. Callers that have already selected a structural source can use this
/// function directly in tests and in future native bridges.
#[cfg(test)]
pub(crate) fn write_annotation_name_index(
    document: &impl PdfObjectSource,
    output_path: &Path,
) -> Result<()> {
    write_annotation_name_index_with_chunk_limit(
        document,
        output_path,
        ANNOTATION_INDEX_CHUNK_BYTES,
    )
}

#[cfg(test)]
pub(crate) fn write_annotation_name_index_path(
    input_path: &Path,
    output_path: &Path,
) -> Result<()> {
    if annotation_index_paths_alias(input_path, output_path)? {
        return Err(domain_error(
            NativeErrorCode::InvalidRequest,
            "Annotation index output must not alias the PDF input",
        ));
    }

    let document = SourcePdf::open_path(input_path)
        .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?
        .document;
    assert_plaintext_base(
        &document,
        "Encrypted PDFs are not supported by the annotation index operation",
    )?;

    write_annotation_name_index(&document, output_path)
}

/// Streams the JSONL annotation name index of `source` into `write_chunk`.
pub(crate) fn write_annotation_name_index_to_sink<S: ByteSource>(
    source: S,
    len: u64,
    write_chunk: impl FnMut(&[u8]) -> Result<()>,
) -> Result<u32> {
    let document = SourcePdf::open_for_annotation_name_index(source, len)
        .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?
        .document;
    assert_plaintext_base(
        &document,
        "Encrypted PDFs are not supported by the annotation index operation",
    )?;
    write_annotation_name_index_entries(&document, write_chunk)
}

fn write_annotation_name_index_entries(
    document: &Document,
    mut write_chunk: impl FnMut(&[u8]) -> Result<()>,
) -> Result<u32> {
    let page_ids = document.page_ids();
    let page_count = u64::try_from(page_ids.len())?;
    let page_count_u32 = u32::try_from(page_count)?;
    let chunk_limit = ANNOTATION_INDEX_CHUNK_BYTES;
    let header = format!(
        "{{\"format\":\"{ANNOTATION_INDEX_FORMAT}\",\"schemaVersion\":{ANNOTATION_INDEX_SCHEMA_VERSION},\"pageCount\":{page_count},\"chunkBytes\":{chunk_limit}}}\n"
    );
    write_chunk(header.as_bytes())?;
    let mut chunk = JsonlChunk::indexed(0);
    let mut next_chunk_index = 0_u64;
    for (page_number, page_id) in page_ids {
        let page_index = u64::from(
            page_number
                .checked_sub(1)
                .ok_or("PDF page numbering must start at one")?,
        );
        for object in get_page_annots(document, page_id)? {
            let entry = if let Ok(object_id) = object.as_reference() {
                let Ok(annotation) = document.dictionary(object_id) else {
                    continue;
                };
                annotation_index_entry(
                    page_index,
                    u64::from(object_id.0),
                    u64::from(object_id.1),
                    annotation,
                )
            } else if let Ok(annotation) = object.as_dict() {
                annotation_index_entry(page_index, 0, 0, annotation)
            } else {
                continue;
            };
            let encoded = serde_json::to_vec(&entry)?;
            if !chunk.try_push(&encoded, chunk_limit) {
                if chunk.entry_count == 0 {
                    return Err(domain_error(
                        NativeErrorCode::TooLarge,
                        "Annotation index entry exceeds the 4 MiB chunk limit",
                    ));
                }
                let finished =
                    std::mem::replace(&mut chunk, JsonlChunk::indexed(next_chunk_index)).finish();
                write_chunk(&finished)?;
                next_chunk_index = next_chunk_index
                    .checked_add(1)
                    .ok_or("Annotation index chunk number overflow")?;
                chunk = JsonlChunk::indexed(next_chunk_index);
                if !chunk.try_push(&encoded, chunk_limit) {
                    return Err(domain_error(
                        NativeErrorCode::TooLarge,
                        "Annotation index entry exceeds the 4 MiB chunk limit",
                    ));
                }
            }
        }
    }
    if chunk.entry_count > 0 {
        write_chunk(&chunk.finish())?;
    }
    Ok(page_count_u32)
}

#[cfg(test)]
pub(crate) fn annotation_index_paths_alias(input_path: &Path, output_path: &Path) -> Result<bool> {
    if input_path == output_path {
        return Ok(true);
    }

    let input_path = fs::canonicalize(input_path).map_err(|error| {
        domain_error(
            NativeErrorCode::Io,
            format!("Failed to resolve PDF input path: {error}"),
        )
    })?;
    let output_path = match fs::canonicalize(output_path) {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(domain_error(
                NativeErrorCode::Io,
                format!("Failed to resolve annotation index output path: {error}"),
            ))
        }
    };
    Ok(input_path == output_path)
}

#[cfg(test)]
fn write_annotation_name_index_with_chunk_limit(
    document: &impl PdfObjectSource,
    output_path: &Path,
    chunk_limit: usize,
) -> Result<()> {
    let page_ids = document.page_ids();
    let page_count = u64::try_from(page_ids.len())?;
    let mut writer = AnnotationIndexWriter::new(output_path, page_count, chunk_limit)?;

    for (page_number, page_id) in page_ids {
        let page_index = u64::from(
            page_number
                .checked_sub(1)
                .ok_or("PDF page numbering must start at one")?,
        );
        for object in get_page_annots(document, page_id)? {
            if let Ok(object_id) = object.as_reference() {
                let Ok(annotation) = document.dictionary(object_id) else {
                    continue;
                };
                writer.push(annotation_index_entry(
                    page_index,
                    u64::from(object_id.0),
                    u64::from(object_id.1),
                    annotation,
                ))?;
                continue;
            }

            // Object number zero with generation zero is a reserved page-presence
            // marker for a direct (inline) annotation dictionary. It records presence
            // so the renderer skips only pages proven to have no annotations, without
            // fabricating an indirect object identity.
            if let Ok(annotation) = object.as_dict() {
                writer.push(annotation_index_entry(page_index, 0, 0, annotation))?;
            }
        }
    }

    writer.finish()
}

fn annotation_reference(object: &Object) -> Option<ObjectId> {
    object.as_reference().ok()
}

fn annotation_subtype_text(annotation: &Dictionary) -> String {
    annotation
        .get(b"Subtype")
        .ok()
        .and_then(|object| object.as_name().ok())
        .map(|name| String::from_utf8_lossy(name).into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "Unknown".to_string())
}

#[cfg(test)]
struct AnnotationIndexWriter {
    output: AtomicOutput,
    chunk_limit: usize,
    chunk: JsonlChunk,
    next_chunk_index: u64,
    total_bytes: u64,
}

#[cfg(test)]
impl AnnotationIndexWriter {
    #[cfg(test)]
    fn new(output_path: &Path, page_count: u64, chunk_limit: usize) -> Result<Self> {
        if !(64..=ANNOTATION_INDEX_CHUNK_BYTES).contains(&chunk_limit) {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                "Annotation index chunk limit must fit its JSON envelope and stay within 4 MiB",
            ));
        }

        let output = AtomicOutput::create(output_path)?;
        #[cfg(unix)]
        output
            .file()?
            .set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;

        let mut writer = Self {
            output,
            chunk_limit,
            chunk: JsonlChunk::indexed(0),
            next_chunk_index: 0,
            total_bytes: 0,
        };
        let header = format!(
            "{{\"format\":\"{ANNOTATION_INDEX_FORMAT}\",\"schemaVersion\":{ANNOTATION_INDEX_SCHEMA_VERSION},\"pageCount\":{page_count},\"chunkBytes\":{chunk_limit}}}\n"
        );
        writer.write_bounded(header.as_bytes())?;
        Ok(writer)
    }

    #[cfg(test)]
    fn push(&mut self, entry: AnnotationIndexEntry) -> Result<()> {
        let encoded_entry = serde_json::to_vec(&entry)?;
        if !self.chunk.try_push(&encoded_entry, self.chunk_limit) {
            if self.chunk.entry_count == 0 {
                return Err(domain_error(
                    NativeErrorCode::TooLarge,
                    "Annotation index entry exceeds the 4 MiB chunk limit",
                ));
            }
            self.flush_chunk()?;
            if !self.chunk.try_push(&encoded_entry, self.chunk_limit) {
                return Err(domain_error(
                    NativeErrorCode::TooLarge,
                    "Annotation index entry exceeds the 4 MiB chunk limit",
                ));
            }
        }
        Ok(())
    }

    #[cfg(test)]
    fn flush_chunk(&mut self) -> Result<()> {
        if self.chunk.entry_count == 0 {
            return Ok(());
        }
        let chunk =
            std::mem::replace(&mut self.chunk, JsonlChunk::indexed(self.next_chunk_index)).finish();
        self.write_bounded(&chunk)?;
        self.next_chunk_index = self
            .next_chunk_index
            .checked_add(1)
            .ok_or("Annotation index chunk number overflow")?;
        self.chunk = JsonlChunk::indexed(self.next_chunk_index);
        Ok(())
    }

    #[cfg(test)]
    fn write_bounded(&mut self, bytes: &[u8]) -> Result<()> {
        let next_total = self
            .total_bytes
            .checked_add(u64::try_from(bytes.len())?)
            .ok_or("Annotation index sidecar byte count overflow")?;
        self.output.file_mut()?.write_all(bytes)?;
        self.total_bytes = next_total;
        Ok(())
    }

    #[cfg(test)]
    fn finish(mut self) -> Result<()> {
        self.flush_chunk()?;
        self.output.publish()?;
        Ok(())
    }
}

pub(crate) struct JsonlChunk {
    bytes: Vec<u8>,
    pub(crate) entry_count: usize,
}

impl JsonlChunk {
    pub(crate) fn new(prefix: String) -> Self {
        Self {
            bytes: prefix.into_bytes(),
            entry_count: 0,
        }
    }

    pub(crate) fn indexed(index: u64) -> Self {
        Self::new(format!("{{\"chunkIndex\":{index},\"entries\":["))
    }

    pub(crate) fn try_push(&mut self, entry: &[u8], chunk_limit: usize) -> bool {
        let separator_bytes = usize::from(self.entry_count > 0);
        let Some(candidate_len) = self
            .bytes
            .len()
            .checked_add(separator_bytes)
            .and_then(|length| length.checked_add(entry.len()))
            .and_then(|length| length.checked_add(3))
        else {
            return false;
        };
        if candidate_len > chunk_limit {
            return false;
        }
        if separator_bytes != 0 {
            self.bytes.push(b',');
        }
        self.bytes.extend_from_slice(entry);
        self.entry_count += 1;
        true
    }

    pub(crate) fn finish(mut self) -> Vec<u8> {
        self.bytes.extend_from_slice(b"]}\n");
        self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{dictionary, Document, Object, Stream};
    use serde_json::Value;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::{
        collections::{BTreeMap, HashMap},
        fs,
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };

    fn temporary_path(label: &str, extension: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "evb-pdf-page-ops-annotation-index-{label}-{nonce}.{extension}"
        ))
    }

    fn document_with_annotations(annotation_count: usize) -> (Document, ObjectId, Vec<ObjectId>) {
        let mut document = Document::with_version("1.7");
        let pages_id = document.new_object_id();
        let page_id = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        });
        let mut annotation_ids = Vec::with_capacity(annotation_count);
        let mut page_annots = Vec::with_capacity(annotation_count);
        for index in 0..annotation_count {
            let annotation_id = document.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => "FreeText",
                "NM" => Object::string_literal(format!("note-{index}")),
            });
            annotation_ids.push(annotation_id);
            page_annots.push(Object::Reference(annotation_id));
        }
        document
            .get_dictionary_mut(page_id)
            .unwrap()
            .set("Annots", Object::Array(page_annots));
        document.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
            },
        );
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        document.trailer.set("Root", catalog_id);
        (document, page_id, annotation_ids)
    }

    fn read_sidecar(path: &Path) -> Vec<Value> {
        String::from_utf8(fs::read(path).unwrap())
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn entries(sidecar: &[Value]) -> Vec<&Value> {
        sidecar
            .iter()
            .skip(1)
            .flat_map(|chunk| chunk["entries"].as_array().unwrap())
            .collect()
    }

    fn chunks(sidecar: &[Value]) -> &[Value] {
        // The first JSONL record is the header. Every following record is a
        // self-contained chunk that can be parsed without reading later lines.
        sidecar.get(1..).unwrap_or_default()
    }

    #[test]
    fn indexes_named_free_text_and_popup_parent_references() {
        let (mut document, page_id, _) = document_with_annotations(0);
        let popup_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Popup",
            "Parent" => Object::Reference((99, 0)),
        });
        let free_text_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "FreeText",
            "NM" => Object::string_literal("named-free-text"),
            "Popup" => popup_id,
        });
        document
            .get_dictionary_mut(popup_id)
            .unwrap()
            .set("Parent", Object::Reference(free_text_id));
        document.get_dictionary_mut(page_id).unwrap().set(
            "Annots",
            Object::Array(vec![
                Object::Reference(free_text_id),
                Object::Reference(popup_id),
            ]),
        );
        let output = temporary_path("named", "json");

        write_annotation_name_index(&document, &output).unwrap();

        let sidecar = read_sidecar(&output);
        assert_eq!(sidecar[0]["format"], ANNOTATION_INDEX_FORMAT);
        assert_eq!(sidecar[0]["schemaVersion"], ANNOTATION_INDEX_SCHEMA_VERSION);
        assert_eq!(sidecar[0]["pageCount"], 1);
        let entries = entries(&sidecar);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["pageIndex"], 0);
        assert_eq!(entries[0]["objectNumber"], free_text_id.0);
        assert_eq!(entries[0]["generationNumber"], free_text_id.1);
        assert_eq!(entries[0]["subtype"], "FreeText");
        assert_eq!(entries[0]["name"], "named-free-text");
        assert_eq!(entries[0]["popupRef"]["objectNumber"], popup_id.0);
        assert_eq!(entries[0]["popupRef"]["generationNumber"], popup_id.1);
        assert_eq!(entries[0]["parentRef"], Value::Null);
        assert_eq!(entries[1]["subtype"], "Popup");
        assert_eq!(entries[1]["name"], Value::Null);
        assert_eq!(entries[1]["parentRef"]["objectNumber"], free_text_id.0);
        assert_eq!(entries[1]["parentRef"]["generationNumber"], free_text_id.1);
        assert!(!String::from_utf8_lossy(&fs::read(&output).unwrap()).contains("stream"));

        #[cfg(unix)]
        assert_eq!(
            fs::metadata(&output).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::remove_file(output).unwrap();
    }

    #[test]
    fn emits_a_reserved_presence_marker_for_direct_annotations() {
        let (mut document, page_id, _) = document_with_annotations(0);
        document.get_dictionary_mut(page_id).unwrap().set(
            "Annots",
            Object::Array(vec![Object::Dictionary(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Link",
            })]),
        );
        let output = temporary_path("direct", "json");

        write_annotation_name_index(&document, &output).unwrap();

        let sidecar = read_sidecar(&output);
        let entries = entries(&sidecar);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["pageIndex"], 0);
        assert_eq!(entries[0]["objectNumber"], 0);
        assert_eq!(entries[0]["generationNumber"], 0);
        assert_eq!(entries[0]["subtype"], "Link");
        fs::remove_file(output).unwrap();
    }

    #[test]
    fn splits_chunks_at_the_bound_and_preserves_page_order() {
        let (document, _, annotation_ids) = document_with_annotations(32);
        let output = temporary_path("chunks", "json");
        write_annotation_name_index_with_chunk_limit(&document, &output, 512).unwrap();

        let sidecar = read_sidecar(&output);
        let chunks = chunks(&sidecar);
        assert!(chunks.len() > 1);
        assert_eq!(sidecar[0]["chunkBytes"], 512);
        for chunk in chunks {
            assert!(serde_json::to_vec(chunk).unwrap().len() < 512);
        }
        let entries = entries(&sidecar);
        assert_eq!(entries.len(), annotation_ids.len());
        for (entry, object_id) in entries.into_iter().zip(annotation_ids) {
            assert_eq!(entry["pageIndex"], 0);
            assert_eq!(entry["objectNumber"], object_id.0);
        }
        fs::remove_file(output).unwrap();
    }

    #[test]
    fn emits_safe_page_indexes_beyond_one_hundred_thousand() {
        let page_id = (7, 0);
        let annotation_id = (8, 0);
        let mut objects = HashMap::new();
        objects.insert(
            page_id,
            Object::Dictionary(dictionary! {
                "Type" => "Page",
                "Annots" => vec![Object::Reference(annotation_id)],
            }),
        );
        objects.insert(
            annotation_id,
            Object::Dictionary(dictionary! {
                "Subtype" => "FreeText",
                "NM" => Object::string_literal("large-page-index"),
            }),
        );
        let source = SparsePdfObjectSource {
            objects,
            pages: BTreeMap::from([(100_001, page_id)]),
        };
        let output = temporary_path("large-page-index", "json");

        write_annotation_name_index(&source, &output).unwrap();

        let sidecar = read_sidecar(&output);
        assert_eq!(entries(&sidecar)[0]["pageIndex"], 100_000);
        fs::remove_file(output).unwrap();
    }

    #[test]
    fn stream_contents_are_not_copied_into_the_index() {
        let (mut document, page_id, _) = document_with_annotations(0);
        let stream_id = document.add_object(Stream::new(
            dictionary! {"Length" => 22},
            b"secret stream payload".to_vec(),
        ));
        document
            .get_dictionary_mut(page_id)
            .unwrap()
            .set("Contents", Object::Reference(stream_id));
        let output = temporary_path("stream", "json");

        write_annotation_name_index(&document, &output).unwrap();

        let bytes = fs::read(&output).unwrap();
        assert!(!bytes
            .windows(b"secret stream payload".len())
            .any(|window| window == b"secret stream payload"));
        fs::remove_file(output).unwrap();
    }

    #[test]
    fn path_operation_loads_a_small_pdf_and_writes_the_private_sidecar() {
        let (mut document, _, annotation_ids) = document_with_annotations(1);
        let input = temporary_path("small-input", "pdf");
        let output = temporary_path("small-output", "json");
        document.save(&input).unwrap();

        write_annotation_name_index_path(&input, &output).unwrap();

        let sidecar = read_sidecar(&output);
        assert_eq!(entries(&sidecar).len(), annotation_ids.len());
        assert_eq!(entries(&sidecar)[0]["name"], "note-0");
        fs::remove_file(input).unwrap();
        fs::remove_file(output).unwrap();
    }

    #[test]
    fn path_index_accepts_more_than_one_hundred_thousand_pages() {
        let page_count = 100_001_usize;
        let mut document = Document::with_version("1.7");
        let pages_id = document.new_object_id();
        let mut kids = Vec::with_capacity(page_count);
        for _ in 0..page_count {
            let page_id = document.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
            });
            kids.push(Object::Reference(page_id));
        }
        document.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => kids,
                "Count" => i64::try_from(page_count).unwrap(),
            },
        );
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        document.trailer.set("Root", catalog_id);

        let input = temporary_path("large-page-count-input", "pdf");
        let output = temporary_path("large-page-count-output", "json");
        document.save(&input).unwrap();

        write_annotation_name_index_path(&input, &output).unwrap();

        let sidecar = read_sidecar(&output);
        assert_eq!(sidecar[0]["pageCount"], page_count);
        assert_eq!(entries(&sidecar).len(), 0);
        fs::remove_file(input).unwrap();
        fs::remove_file(output).unwrap();
    }

    struct SparsePdfObjectSource {
        objects: HashMap<ObjectId, Object>,
        pages: BTreeMap<u32, ObjectId>,
    }

    impl PdfObjectSource for SparsePdfObjectSource {
        fn stored_object(&self, object_id: ObjectId) -> Option<&Object> {
            self.objects.get(&object_id)
        }

        fn page_ids(&self) -> BTreeMap<u32, ObjectId> {
            self.pages.clone()
        }

        fn root_id(&self) -> Result<ObjectId> {
            Ok((1, 0))
        }
    }
}

#[cfg(test)]
mod targeted_open_parity {
    use super::*;

    fn index(document: &Document) -> Vec<u8> {
        let mut out = Vec::new();
        write_annotation_name_index_entries(document, |bytes| {
            out.extend_from_slice(bytes);
            Ok(())
        })
        .expect("annotation name index");
        out
    }

    #[test]
    fn targeted_index_follows_indirect_page_types_and_annotation_arrays() {
        use lopdf::dictionary;
        let mut doc = Document::with_version("1.7");
        let pages = doc.new_object_id();
        let first = doc.add_object(dictionary! {"Type" => "Page", "Parent" => pages});
        let kind = doc.add_object(Object::Name(b"Page".to_vec()));
        let name = Object::string_literal("second");
        let annot = doc.add_object(dictionary! {"Subtype" => "Text", "NM" => name});
        let annots = doc.add_object(Object::Array(vec![annot.into()]));
        let second =
            doc.add_object(dictionary! {"Type" => kind, "Parent" => pages, "Annots" => annots});
        doc.set_object(pages, dictionary! {"Type" => "Pages", "Count" => 2, "Kids" => vec![first.into(), second.into()]});
        let root = doc.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages});
        doc.trailer.set("Root", root);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        let expected = index(&doc);
        assert!(String::from_utf8_lossy(&expected).contains("second"));
        let targeted =
            SourcePdf::open_for_annotation_name_index(bytes.as_slice(), bytes.len() as u64)
                .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&index(&targeted.document)),
            String::from_utf8_lossy(&expected)
        );
    }

    #[test]
    fn targeted_open_indexes_like_the_whole_document_on_every_fixture() {
        let mut compared = 0;
        for path in crate::pdf_source::repository_fixture_pdfs() {
            let bytes = std::fs::read(&path).expect("read fixture");
            let len = bytes.len() as u64;
            let Ok(whole) = SourcePdf::open(bytes.as_slice(), len) else {
                continue;
            };
            if whole.document.trailer.has(b"Encrypt") {
                continue;
            }
            let targeted = SourcePdf::open_for_annotation_name_index(bytes.as_slice(), len)
                .unwrap_or_else(|error| panic!("{path:?}: {error}"));
            assert_eq!(
                String::from_utf8_lossy(&index(&targeted.document)),
                String::from_utf8_lossy(&index(&whole.document)),
                "{path:?}"
            );
            compared += 1;
        }
        assert!(compared >= 40, "compared only {compared} indexes");
    }
}
