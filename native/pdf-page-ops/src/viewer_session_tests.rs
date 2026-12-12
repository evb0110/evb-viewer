//! A viewer session answers every read exactly as a stateless read does,
//! whatever it read before, and keeps no more sessions than its bound.
use super::*;
use lopdf::{dictionary, Document, Object, Stream};
use std::cell::Cell;

/// Sources in memory, counting host reads.
#[derive(Clone)]
struct MemoryHost {
    files: Rc<RefCell<Vec<Vec<u8>>>>,
    reads: Rc<Cell<usize>>,
    sink: Rc<RefCell<Vec<u8>>>,
}

impl MemoryHost {
    fn new(file: Vec<u8>) -> Self {
        Self {
            files: Rc::new(RefCell::new(vec![file])),
            reads: Rc::new(Cell::new(0)),
            sink: Rc::new(RefCell::new(Vec::new())),
        }
    }
}

impl FileRequestIo for MemoryHost {
    fn source_len(&self, index: u32) -> io::Result<u64> {
        self.files
            .borrow()
            .get(index as usize)
            .map(|file| file.len() as u64)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "missing source"))
    }

    fn source_read(&self, index: u32, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        self.reads.set(self.reads.get() + 1);
        let files = self.files.borrow();
        let file = files
            .get(index as usize)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "missing source"))?;
        file.as_slice().read_at(offset, buffer)
    }

    fn source_copy(&self, _source: u32, _offset: u64, _len: u64, _at: u64) -> io::Result<bool> {
        Ok(false)
    }

    fn sink_write(&self, offset: u64, buffer: &[u8]) -> io::Result<()> {
        let mut sink = self.sink.borrow_mut();
        let end = offset as usize + buffer.len();
        if sink.len() < end {
            sink.resize(end, 0);
        }
        sink[offset as usize..end].copy_from_slice(buffer);
        Ok(())
    }

    fn sink_read(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        let sink = self.sink.borrow();
        let start = offset as usize;
        buffer.copy_from_slice(&sink[start..start + buffer.len()]);
        Ok(())
    }
}

/// A read's reply and any sink bytes it wrote, or its error.
type Outcome = std::result::Result<(Vec<u8>, Vec<u8>), String>;

fn run(
    runner: &FileRequestRunner<MemoryHost>,
    host: &MemoryHost,
    operation: FileOperation,
    session: u32,
    pages: &[u32],
    payload: &[u8],
) -> Outcome {
    host.sink.borrow_mut().clear();
    let reply = runner
        .execute(FileRequest {
            operation,
            source_count: 1,
            after_page: session,
            pages,
            payload,
        })
        .map_err(|error| error.to_string())?;
    Ok((reply, std::mem::take(&mut *host.sink.borrow_mut())))
}

fn json_reply(outcome: &Outcome) -> Option<serde_json::Value> {
    let (reply, _) = outcome.as_ref().ok()?;
    serde_json::from_slice(reply.get(crate::wasm_abi::BYTES_HEADER.bytes..)?).ok()
}

/// Image resource names a page's display list paints.
fn painted_images(display_list: &serde_json::Value, out: &mut Vec<String>) {
    match display_list {
        serde_json::Value::Object(fields) => {
            if let Some(serde_json::Value::String(resource)) = fields.get("resource") {
                if !out.contains(resource) {
                    out.push(resource.clone());
                }
            }
            fields.values().for_each(|value| painted_images(value, out));
        }
        serde_json::Value::Array(items) => items.iter().for_each(|item| painted_images(item, out)),
        _ => {}
    }
}

/// Every viewer read of `page`, as (operation, pages, payload).
fn page_reads(page: u32) -> Vec<(FileOperation, Vec<u32>, Vec<u8>)> {
    let data = |query: String| (ReadViewerData, Vec::new(), query.into_bytes());
    vec![
        data(format!(r#"{{"kind":"page","pageNumber":{page}}}"#)),
        data(format!(
            r#"{{"kind":"text","pageNumber":{page},"options":{{}}}}"#
        )),
        data(format!(
            r#"{{"kind":"text","pageNumber":{page},"options":{{"includeAnnotationText":true,"includeMarkedContent":true}}}}"#
        )),
        data(format!(r#"{{"kind":"sourceDpi","pageNumber":{page}}}"#)),
        data(format!(r#"{{"kind":"structure","pageNumber":{page}}}"#)),
        data(format!(
            r#"{{"kind":"annotations","pageNumber":{page},"intent":"display","includeLinkText":true}}"#
        )),
        data(r#"{"kind":"document"}"#.to_string()),
        data(r#"{"kind":"labels"}"#.to_string()),
        (ReadPageDisplayList, vec![page], Vec::new()),
        (
            ReadViewerSlice,
            vec![page],
            br#"{"intent":"display"}"#.to_vec(),
        ),
        (
            ReadViewerSlice,
            vec![page],
            br#"{"intent":"print"}"#.to_vec(),
        ),
    ]
}

/// Reads `pages` of `pdf` statelessly and through one session, in that
/// order and then reversed, and checks each pair of replies is identical.
/// Returns the reads compared and the host reads of each mode.
fn compare_session_with_stateless(pdf: Vec<u8>, pages: &[u32]) -> (usize, usize, usize) {
    const SESSION: u32 = 7;
    let host = MemoryHost::new(pdf);
    let runner = FileRequestRunner::new(host.clone());
    let (mut compared, mut stateless_reads, mut session_reads) = (0, 0, 0);
    let order = pages.iter().chain(pages.iter().rev());
    for &page in order {
        let mut reads = page_reads(page);
        let mut index = 0;
        while index < reads.len() {
            let (operation, page_list, payload) = reads[index].clone();
            index += 1;
            host.reads.set(0);
            let stateless = run(&runner, &host, operation, 0, &page_list, &payload);
            stateless_reads += host.reads.replace(0);
            let session = run(&runner, &host, operation, SESSION, &page_list, &payload);
            session_reads += host.reads.replace(0);
            assert_eq!(
                session,
                stateless,
                "session and stateless reads differ: {operation:?} page {page} {}",
                String::from_utf8_lossy(&payload)
            );
            compared += 1;
            if operation == ReadViewerData && payload.starts_with(br#"{"kind":"page""#) {
                if let Some(reference) = json_reply(&stateless).and_then(|page| {
                    Some((page["ref"]["num"].as_u64()?, page["ref"]["gen"].as_u64()?))
                }) {
                    let query = format!(
                        r#"{{"kind":"pageIndex","ref":{{"num":{},"gen":{}}}}}"#,
                        reference.0, reference.1
                    );
                    reads.push((ReadViewerData, Vec::new(), query.into_bytes()));
                }
            }
            if operation == ReadPageDisplayList {
                let mut images = Vec::new();
                if let Some(list) = json_reply(&stateless) {
                    painted_images(&list, &mut images);
                }
                for resource in images.into_iter().take(4) {
                    let request = serde_json::json!({
                        "pageNumber": page,
                        "resource": resource,
                        "maxPixels": 1 << 20,
                    });
                    reads.push((
                        DecodePageImageFile,
                        Vec::new(),
                        serde_json::to_vec(&request).unwrap(),
                    ));
                }
            }
        }
    }
    (compared, stateless_reads, session_reads)
}

fn page_count(pdf: &[u8]) -> Option<u32> {
    let host = MemoryHost::new(pdf.to_vec());
    let runner = FileRequestRunner::new(host.clone());
    let outcome = run(
        &runner,
        &host,
        ReadViewerData,
        0,
        &[],
        br#"{"kind":"document"}"#,
    );
    json_reply(&outcome)?["pageCount"]
        .as_u64()
        .and_then(|count| u32::try_from(count).ok())
}

/// Every fixture page reads the same through a session as without one, for
/// every viewer read, with the session's caches warmed by the pages and
/// reads before it.
#[test]
fn sessions_answer_like_stateless_reads_on_every_fixture_page() {
    let mut compared = 0;
    let mut documents = 0;
    for path in crate::pdf_source::repository_fixture_pdfs() {
        let pdf = std::fs::read(&path).expect("read fixture");
        let Some(count) = page_count(&pdf) else {
            continue;
        };
        let pages = (1..=count.min(12)).collect::<Vec<_>>();
        compared += compare_session_with_stateless(pdf, &pages).0;
        documents += 1;
    }
    assert!(documents >= 80, "read only {documents} fixture documents");
    assert!(compared >= 3_500, "compared only {compared} reads");
}

/// A page tree with inherited `/MediaBox`, `/CropBox`, `/Rotate` and
/// `/Resources` at several depths, leaves at different depths, and pages
/// that override what they inherit. Returns the PDF and, per page, its
/// expected view, rotation and painted text.
/// A page's expected view, rotation and painted text.
type ExpectedPage = ([f64; 4], i64, String);

fn inheritance_tree(depth: usize, width: usize) -> (Vec<u8>, Vec<ExpectedPage>) {
    let mut doc = Document::with_version("1.7");
    let font = |doc: &mut Document, name: &str| {
        doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => name,
            "Encoding" => "WinAnsiEncoding",
        })
    };
    let helvetica = font(&mut doc, "Helvetica");
    let times = font(&mut doc, "Times-Roman");
    let resources = |font: ObjectId| dictionary! { "Font" => dictionary! { "F1" => font } };
    let rect = |r: [f64; 4]| Object::Array(r.iter().map(|&v| Object::Real(v as f32)).collect());

    struct Inherited {
        media: [f64; 4],
        crop: Option<[f64; 4]>,
        rotate: i64,
        font: &'static str,
    }
    let mut expected = Vec::new();
    // Builds a /Pages node holding `kids`: a negative entry is a leaf page,
    // otherwise a nested node of that many levels.
    #[allow(clippy::too_many_arguments)]
    fn node(
        doc: &mut Document,
        parent: Option<ObjectId>,
        depth: usize,
        width: usize,
        state: &Inherited,
        fonts: (ObjectId, ObjectId),
        expected: &mut Vec<ExpectedPage>,
        rect: &dyn Fn([f64; 4]) -> Object,
        resources: &dyn Fn(ObjectId) -> Dictionary,
    ) -> ObjectId {
        let id = doc.new_object_id();
        let mut dict = dictionary! { "Type" => "Pages" };
        if let Some(parent) = parent {
            dict.set("Parent", parent);
        }
        // Each level changes one inherited attribute.
        let mut next = Inherited {
            media: state.media,
            crop: state.crop,
            rotate: state.rotate,
            font: state.font,
        };
        match depth % 4 {
            0 => {
                next.media = [0.0, 0.0, 600.0 + depth as f64, 800.0];
                dict.set("MediaBox", rect(next.media));
            }
            1 => {
                next.crop = Some([10.0, 20.0, 300.0 + depth as f64, 400.0]);
                dict.set("CropBox", rect(next.crop.unwrap()));
            }
            2 => {
                next.rotate = (next.rotate + 90) % 360;
                dict.set("Rotate", next.rotate);
            }
            _ => {
                next.font = if next.font == "Helvetica" {
                    "Times-Roman"
                } else {
                    "Helvetica"
                };
                let font = if next.font == "Helvetica" {
                    fonts.0
                } else {
                    fonts.1
                };
                dict.set("Resources", resources(font));
            }
        }
        let mut kids = Vec::new();
        let mut count = 0_i64;
        for kid in 0..width {
            // Unbalanced: the first kid of each node is a leaf, the rest
            // nest deeper until depth runs out.
            if kid == 0 || depth == 0 {
                let text = format!("Page {} depth {depth}", expected.len() + 1);
                let content = doc.add_object(Stream::new(
                    Dictionary::new(),
                    format!("BT /F1 12 Tf 72 300 Td ({text}) Tj ET").into_bytes(),
                ));
                let mut page = dictionary! {
                    "Type" => "Page",
                    "Parent" => id,
                    "Contents" => content,
                };
                let mut view = next.crop.unwrap_or(next.media);
                let mut rotate = next.rotate;
                // Every third leaf overrides what it inherits.
                if expected.len() % 3 == 2 {
                    view = [5.0, 5.0, 205.0, 305.0];
                    page.set("CropBox", rect(view));
                    rotate = 270;
                    page.set("Rotate", rotate);
                }
                let page_id = doc.add_object(page);
                expected.push((view, rotate, text));
                kids.push(Object::Reference(page_id));
                count += 1;
            } else {
                let child = node(
                    doc,
                    Some(id),
                    depth - 1,
                    width,
                    &next,
                    fonts,
                    expected,
                    rect,
                    resources,
                );
                count += doc
                    .get_dictionary(child)
                    .unwrap()
                    .get(b"Count")
                    .unwrap()
                    .as_i64()
                    .unwrap();
                kids.push(Object::Reference(child));
            }
        }
        dict.set("Kids", kids);
        dict.set("Count", count);
        doc.objects.insert(id, Object::Dictionary(dict));
        id
    }
    let root_state = Inherited {
        media: [0.0, 0.0, 612.0, 792.0],
        crop: None,
        rotate: 0,
        font: "Helvetica",
    };
    let mut root = None;
    // Root resources and MediaBox, then the tree.
    let pages = node(
        &mut doc,
        None,
        depth,
        width,
        &root_state,
        (helvetica, times),
        &mut expected,
        &rect,
        &resources,
    );
    if let Ok(Object::Dictionary(dict)) = doc.get_object_mut(pages) {
        dict.set("Resources", resources(helvetica));
        if !dict.has(b"MediaBox") {
            dict.set("MediaBox", rect(root_state.media));
        }
        root = Some(pages);
    }
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root.unwrap() });
    doc.trailer.set("Root", catalog);
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    (out, expected)
}

/// Pages of a deep, unbalanced tree inherit their geometry and resources
/// through a session exactly as the tree defines them, in any read order.
#[test]
fn sessions_resolve_inherited_page_attributes_on_deep_unbalanced_trees() {
    // A 12-level spine whose every node also holds a leaf, and a wider tree.
    for (depth, width) in [(12, 2), (4, 3)] {
        check_inherited_page_attributes(depth, width);
    }
}

fn check_inherited_page_attributes(depth: usize, width: usize) {
    const SESSION: u32 = 9;
    let (pdf, expected) = inheritance_tree(depth, width);
    assert!(expected.len() >= 14, "tree has {} pages", expected.len());
    let host = MemoryHost::new(pdf.clone());
    let runner = FileRequestRunner::new(host.clone());
    // Last page first, then interleaved, so cached state from far branches
    // precedes each read.
    let count = expected.len() as u32;
    let mut order = (1..=count).rev().collect::<Vec<_>>();
    order.extend((1..=count).step_by(2));
    order.extend((2..=count).step_by(2));
    for page in order {
        let (view, rotate, text) = &expected[page as usize - 1];
        let page_json = json_reply(&run(
            &runner,
            &host,
            ReadViewerData,
            SESSION,
            &[],
            format!(r#"{{"kind":"page","pageNumber":{page}}}"#).as_bytes(),
        ))
        .unwrap_or_else(|| panic!("page {page} reply"));
        let actual_view = page_json["view"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_f64().unwrap())
            .collect::<Vec<_>>();
        for (actual, expected) in actual_view.iter().zip(view) {
            assert!(
                (actual - expected).abs() < 1e-3,
                "page {page} view {actual_view:?} != {view:?}"
            );
        }
        assert_eq!(
            page_json["rotation"].as_i64(),
            Some(*rotate),
            "page {page} rotation"
        );
        let text_json = json_reply(&run(
            &runner,
            &host,
            ReadViewerData,
            SESSION,
            &[],
            format!(r#"{{"kind":"text","pageNumber":{page},"options":{{}}}}"#).as_bytes(),
        ))
        .unwrap_or_else(|| panic!("page {page} text reply"));
        let painted = text_json["content"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|item| item["str"].as_str())
            .collect::<String>();
        assert_eq!(&painted, text, "page {page} text");
    }
    // And every read of the tree agrees with stateless reads.
    let pages = (1..=count).collect::<Vec<_>>();
    compare_session_with_stateless(pdf, &pages);
}

/// The guest keeps at most `MAX_CACHED_VISIBILITY_SESSIONS` viewer sessions,
/// evicting the least recently used, and `close` ends one.
#[test]
fn viewer_sessions_are_bounded_and_close() {
    let (pdf, _) = inheritance_tree(4, 3);
    let host = MemoryHost::new(pdf);
    let runner = FileRequestRunner::new(host.clone());
    let query = br#"{"kind":"sourceDpi","pageNumber":1}"#;
    for id in 1..=MAX_CACHED_VISIBILITY_SESSIONS as u32 + 2 {
        run(&runner, &host, ReadViewerData, id, &[], query).unwrap();
    }
    let open = |runner: &FileRequestRunner<MemoryHost>| {
        runner
            .viewer_sessions
            .borrow()
            .iter()
            .map(|(id, _)| *id)
            .collect::<Vec<_>>()
    };
    assert_eq!(open(&runner), [3, 4, 5, 6]);
    // A read moves its session to most recent.
    run(&runner, &host, ReadViewerData, 3, &[], query).unwrap();
    assert_eq!(open(&runner), [4, 5, 6, 3]);
    let closed = runner
        .execute(FileRequest {
            operation: ReadViewerData,
            source_count: 0,
            after_page: 5,
            pages: &[],
            payload: b"close",
        })
        .unwrap();
    assert_eq!(closed, encode_bytes(RESPONSE_JSON, b"{}".to_vec()).unwrap());
    assert_eq!(open(&runner), [4, 6, 3]);
    // A failed read drops its session.
    assert!(run(
        &runner,
        &host,
        ReadViewerData,
        4,
        &[],
        br#"{"kind":"page","pageNumber":999}"#
    )
    .is_err());
    assert_eq!(open(&runner), [6, 3]);
}

/// A session reads each source byte range once across its requests: after
/// the first pages, the next pages read far less than stateless reads do.
#[test]
fn sessions_reuse_what_earlier_requests_read() {
    let (pdf, expected) = inheritance_tree(4, 3);
    let pages = (1..=expected.len() as u32).collect::<Vec<_>>();
    let (_, stateless_reads, session_reads) = compare_session_with_stateless(pdf, &pages);
    assert!(
        session_reads * 4 < stateless_reads,
        "session read {session_reads} times, stateless {stateless_reads}"
    );
}
