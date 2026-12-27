//! EVB-specific viewer bridge over `evb_pdf_reader::pdf_source::viewer`.
//!
//! Core sparse loading, viewer sessions, annotations, structure, layers, and
//! slicing live in `evb-pdf-reader`. This module adds EVB's full appearance
//! flattener, live FreeText edits, stamp image extraction, physical source DPI,
//! display-list program extraction, and decoded page image output.

#[cfg(test)]
pub(crate) use evb_pdf_reader::pdf_source::viewer::{
    load_viewer_image_source, load_viewer_page_source, load_viewer_page_text_source,
};
pub(crate) use evb_pdf_reader::pdf_source::viewer::{
    viewer_index, viewer_page_needs_appearance, PageRead, Reference, ViewerIndexes,
    ViewerSourceSession,
};

#[path = "viewer_appearances.rs"]
pub(crate) mod appearances;
#[path = "viewer_data.rs"]
pub(crate) mod data;
#[path = "viewer_dpi.rs"]
pub(crate) mod dpi;
#[path = "viewer_stamp.rs"]
pub(crate) mod stamp;

pub(crate) mod slice {
    pub(crate) use evb_pdf_reader::pdf_source::viewer::slice::*;
}

#[cfg(test)]
use evb_pdf_reader::pdf_source::viewer::slice::{
    packed_scan::fill_black_runs, read_selected_page_slice, read_viewer_page_slice,
};
#[cfg(test)]
#[path = "viewer_slice_tests.rs"]
mod slice_tests;

#[cfg(test)]
#[path = "viewer_packed_scan_tests.rs"]
mod packed_scan_tests;

pub use appearances::evb_read_viewer_slice_with_prefix;
#[cfg(test)]
pub(crate) use appearances::read_viewer_slice;
pub use data::evb_read_viewer_data;
#[cfg(test)]
pub(crate) use data::read_viewer_data;

use crate::pdf_source::ByteSource;
use crate::types::Result;
use std::io::Write;

/// The page's display list (`OP_READ_PAGE_DISPLAY_LIST`).
pub(crate) fn evb_read_page_display_list<S: ByteSource>(
    session: &mut ViewerSourceSession<S>,
    page_number: u32,
) -> Result<Vec<u8>> {
    let (pdf, id) = session.page(page_number, PageRead::Paint)?;
    crate::viewer_resources::viewer_program(&pdf, id)
}

/// Decodes one page image (`OP_DECODE_PAGE_IMAGE_FILE`) into `output`.
pub(crate) fn evb_decode_page_image<S: ByteSource>(
    session: &mut ViewerSourceSession<S>,
    tail: &[u8],
    output: &mut impl Write,
) -> Result<crate::viewer_resources::images::DecodePageImageReport> {
    use crate::viewer_resources::images;
    let request = images::parse_decode_page_image_request(tail)?;
    let resource = request.resource.as_bytes();
    let (pdf, id) = session.page(request.page_number, PageRead::Image(resource))?;
    images::decode_page_image_from_loaded(
        &pdf,
        id,
        resource,
        request.max_pixels,
        request.target_size(),
        output,
    )
}

pub(crate) enum StrictAliasError {
    Cycle,
    Limit,
    Load(Box<dyn std::error::Error>),
}

/// Strictly resolves an indirect reference chain up to `PDF_REFERENCE_LIMIT`.
/// Returns `Ok(None)` when the chain reaches `null`, a missing/free object, or
/// an object in `forbidden_ids`.
pub(crate) fn resolve_alias_strict<S: ByteSource + ?Sized>(
    target: &mut crate::pdf_source::TargetedLoader<'_, '_, S>,
    start: lopdf::ObjectId,
    alias_map: &mut std::collections::HashMap<lopdf::ObjectId, Option<lopdf::ObjectId>>,
    forbidden_ids: Option<&std::collections::HashSet<lopdf::ObjectId>>,
) -> std::result::Result<Option<lopdf::ObjectId>, StrictAliasError> {
    let is_forbidden = |id: &lopdf::ObjectId| forbidden_ids.is_some_and(|set| set.contains(id));
    if is_forbidden(&start) {
        return Ok(None);
    }
    if let Some(&cached) = alias_map.get(&start) {
        return Ok(cached.filter(|id| !is_forbidden(id)));
    }

    let mut current = start;
    let mut hops = Vec::new();
    for _ in 0..crate::types::PDF_REFERENCE_LIMIT {
        if is_forbidden(&current) {
            for hop in hops {
                alias_map.insert(hop, None);
            }
            alias_map.insert(current, None);
            return Ok(None);
        }
        if let Some(&cached) = alias_map.get(&current) {
            let resolved = cached.filter(|id| !is_forbidden(id));
            for hop in hops {
                alias_map.insert(hop, resolved);
            }
            return Ok(resolved);
        }
        if hops.contains(&current) {
            return Err(StrictAliasError::Cycle);
        }
        hops.push(current);
        target
            .ensure_object(current)
            .map_err(StrictAliasError::Load)?;
        match target.document.objects.get(&current) {
            Some(lopdf::Object::Reference(next_id)) => current = *next_id,
            Some(lopdf::Object::Null) | None => {
                for hop in hops {
                    alias_map.insert(hop, None);
                }
                return Ok(None);
            }
            Some(_) => {
                for hop in hops {
                    alias_map.insert(hop, Some(current));
                }
                return Ok(Some(current));
            }
        }
    }
    Err(StrictAliasError::Limit)
}

#[cfg(test)]
mod viewer_source {
    use super::{
        load_viewer_image_source, load_viewer_page_source, load_viewer_page_text_source,
        read_viewer_data, read_viewer_slice, ByteSource,
    };
    use crate::incremental_document::RawStreamSource;
    use crate::pdf_source::{
        RangeCacheSource, ScanCleanupSourceSession, SourcePdf, FIRST_WINDOW_BYTES,
    };
    use crate::types::{PageTreeResolver, PAGE_TREE_DEPTH_LIMIT};
    use evb_native_support::{NativeError, NativeErrorCode};
    use lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream};
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::io::{self, Write};

    /// Recording byte source that logs every range read without copying the
    /// underlying PDF buffer.
    struct RecordingSource<'a> {
        bytes: &'a [u8],
        reads: RefCell<Vec<(u64, u64)>>,
    }

    impl<'a> RecordingSource<'a> {
        fn new(bytes: &'a [u8]) -> Self {
            Self {
                bytes,
                reads: RefCell::new(Vec::new()),
            }
        }

        fn total_bytes_read(&self) -> u64 {
            self.reads.borrow().iter().map(|(_, len)| *len).sum()
        }

        fn read_count(&self) -> usize {
            self.reads.borrow().len()
        }

        fn overlaps(&self, start: u64, end: u64) -> bool {
            assert!(start < end);
            self.reads.borrow().iter().any(|&(r_start, r_len)| {
                let r_end = r_start.saturating_add(r_len);
                r_start < end && start < r_end
            })
        }
    }

    impl ByteSource for RecordingSource<'_> {
        fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
            self.reads.borrow_mut().push((offset, buffer.len() as u64));
            self.bytes.read_at(offset, buffer)
        }

        fn copy_range(&self, offset: u64, len: u64, output: &mut impl Write) -> io::Result<()> {
            self.reads.borrow_mut().push((offset, len));
            self.bytes.copy_range(offset, len, output)
        }
    }

    fn save_pdf(doc: &mut Document) -> Vec<u8> {
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    }

    fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack
            .windows(needle.len())
            .position(|window| window == needle)
    }

    fn build_flat_pdf_with_padding(
        page_count: usize,
        content_padding_bytes: usize,
    ) -> (Vec<u8>, Vec<ObjectId>, Vec<ObjectId>) {
        let mut doc = Document::with_version("1.7");
        let root_pages_id = doc.new_object_id();
        let mut kids = Vec::with_capacity(page_count);
        let mut page_ids = Vec::with_capacity(page_count);
        let mut content_ids = Vec::with_capacity(page_count);

        for index in 0..page_count {
            let mut payload =
                format!("q 0 0 100 100 re f Q % PAGE_MARKER_{index:04}_").into_bytes();
            if payload.len() < content_padding_bytes {
                payload.resize(content_padding_bytes, b' ');
            }
            let content_id = doc.add_object(Stream::new(Dictionary::new(), payload));
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => root_pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Contents" => content_id,
                "Resources" => dictionary! {},
            });
            kids.push(Object::Reference(page_id));
            page_ids.push(page_id);
            content_ids.push(content_id);
        }

        doc.set_object(
            root_pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => kids,
                "Count" => page_count as i64,
            },
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => root_pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        (save_pdf(&mut doc), page_ids, content_ids)
    }

    fn build_nested_pdf(
        branches: usize,
        pages_per_branch: usize,
        indirect_branch_kids: bool,
    ) -> (Vec<u8>, Vec<ObjectId>, Vec<ObjectId>, Vec<ObjectId>) {
        let mut doc = Document::with_version("1.7");
        let root_pages_id = doc.new_object_id();
        let mut root_kids = Vec::with_capacity(branches + 1);
        let mut branch_ids = Vec::with_capacity(branches);
        let mut branch_kids_ids = Vec::new();
        let mut page_ids = Vec::with_capacity(branches * pages_per_branch);

        // Insert one legitimate empty `/Pages` node (`/Count 0`) in the middle
        // to verify empty subtrees do not confuse prefix counting.
        let empty_branch_id = doc.add_object(dictionary! {
            "Type" => "Pages",
            "Parent" => root_pages_id,
            "Kids" => Vec::<Object>::new(),
            "Count" => 0,
        });

        for branch in 0..branches {
            if branch == branches / 2 {
                root_kids.push(Object::Reference(empty_branch_id));
            }
            let branch_id = doc.new_object_id();
            let mut kids = Vec::with_capacity(pages_per_branch);
            for slot in 0..pages_per_branch {
                let page_num = branch * pages_per_branch + slot + 1;
                let content_id = doc.add_object(Stream::new(
                    Dictionary::new(),
                    format!("q 10 10 50 50 re f Q % p{page_num}").into_bytes(),
                ));
                let page_id = doc.add_object(dictionary! {
                    "Type" => "Page",
                    "Parent" => branch_id,
                    "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                    "Contents" => content_id,
                    "Resources" => dictionary! {},
                });
                kids.push(Object::Reference(page_id));
                page_ids.push(page_id);
            }
            let kids_entry: Object = if indirect_branch_kids {
                let kids_id = doc.add_object(Object::Array(kids));
                branch_kids_ids.push(kids_id);
                Object::Reference(kids_id)
            } else {
                Object::Array(kids)
            };
            doc.set_object(
                branch_id,
                dictionary! {
                    "Type" => "Pages",
                    "Parent" => root_pages_id,
                    "Kids" => kids_entry,
                    "Count" => pages_per_branch as i64,
                },
            );
            branch_ids.push(branch_id);
            root_kids.push(Object::Reference(branch_id));
        }

        doc.set_object(
            root_pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => root_kids,
                "Count" => (branches * pages_per_branch) as i64,
            },
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => root_pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        (save_pdf(&mut doc), branch_ids, branch_kids_ids, page_ids)
    }

    #[test]
    fn sparse_flat_tree_visits_only_requested_page_and_matches_resolver() {
        let (bytes, page_ids, content_ids) = build_flat_pdf_with_padding(300, 8 * 1024);
        let len = bytes.len() as u64;

        let eager = SourcePdf::open(&bytes[..], len).unwrap();
        let eager_resolver = PageTreeResolver::new(&eager.document).unwrap();
        let expected_id = eager_resolver.page_id(&eager.document, 150).unwrap();
        assert_eq!(expected_id, page_ids[149]);

        let mut session = ScanCleanupSourceSession::open(&bytes[..], len).unwrap();
        let session_pages = session.ensure_pages_loaded(&[150]).unwrap();
        assert_eq!(session_pages[0].1, expected_id);

        let recording = RecordingSource::new(&bytes);
        let (sparse, page_id) = load_viewer_page_source(&recording, len, 150).unwrap();
        assert_eq!(page_id, expected_id);

        // Only catalog, root /Pages, target page, and target content skeleton
        // should be present in the sparse document.
        assert!(sparse.document.objects.contains_key(&page_ids[149]));
        assert!(sparse.document.objects.contains_key(&content_ids[149]));
        assert!(!sparse.document.objects.contains_key(&page_ids[0]));
        assert!(!sparse.document.objects.contains_key(&page_ids[148]));
        assert!(!sparse.document.objects.contains_key(&page_ids[150]));
        assert!(!sparse.document.objects.contains_key(&page_ids[299]));
        assert!(
            sparse.document.objects.len() <= 8,
            "expected <= 8 loaded objects on flat tree, got {}",
            sparse.document.objects.len()
        );

        // Distant pages' content bodies and object headers were never touched.
        let distant_early = find_subslice(&bytes, b"PAGE_MARKER_0010_").unwrap() as u64;
        let distant_late = find_subslice(&bytes, b"PAGE_MARKER_0280_").unwrap() as u64;
        assert!(!recording.overlaps(distant_early, distant_early + 4096));
        assert!(!recording.overlaps(distant_late, distant_late + 4096));

        // Target /Contents is a stream skeleton whose body stays empty until
        // read on demand via `raw_stream`.
        let content_stream = sparse
            .document
            .get_object(content_ids[149])
            .unwrap()
            .as_stream()
            .unwrap();
        assert!(content_stream.content.is_empty());
        let raw = sparse.raw_stream(content_ids[149], 64 * 1024).unwrap();
        assert!(raw.starts_with(b"q 0 0 100 100 re f Q % PAGE_MARKER_0149_"));
    }

    #[test]
    fn sparse_nested_tree_count_aware_prefix_skips_unvisited_subtrees() {
        let (bytes, branch_ids, branch_kids_ids, page_ids) = build_nested_pdf(20, 50, true);
        let len = bytes.len() as u64;

        let eager = SourcePdf::open(&bytes[..], len).unwrap();
        let eager_resolver = PageTreeResolver::new(&eager.document).unwrap();

        for page_number in [1_u32, 50, 51, 500, 501, 523, 1000] {
            let expected_id = eager_resolver
                .page_id(&eager.document, page_number)
                .unwrap();
            let (_sparse, actual_id) =
                load_viewer_page_source(&bytes[..], len, page_number).unwrap();
            assert_eq!(actual_id, expected_id, "mismatch on page {page_number}");
            assert_eq!(actual_id, page_ids[(page_number - 1) as usize]);
        }

        // Inspect exact sparsity for page 523 (branch index 10, leaf index 22).
        let (sparse, page_id) = load_viewer_page_source(&bytes[..], len, 523).unwrap();
        assert_eq!(page_id, page_ids[522]);

        // Preceding branches (0..10) loaded only their `/Pages` dicts to read
        // `/Count`; their indirect `/Kids` arrays and leaf pages stayed unread.
        for prior_branch in 0..10 {
            assert!(sparse
                .document
                .objects
                .contains_key(&branch_ids[prior_branch]));
            assert!(
                !sparse
                    .document
                    .objects
                    .contains_key(&branch_kids_ids[prior_branch]),
                "prior branch {prior_branch} /Kids array should not be loaded"
            );
            assert!(!sparse
                .document
                .objects
                .contains_key(&page_ids[prior_branch * 50]));
        }

        // Following branches (11..20) were not visited at all.
        for later_branch in 11..20 {
            assert!(
                !sparse
                    .document
                    .objects
                    .contains_key(&branch_ids[later_branch]),
                "later branch {later_branch} should not be loaded"
            );
            assert!(!sparse
                .document
                .objects
                .contains_key(&branch_kids_ids[later_branch]));
            assert!(!sparse
                .document
                .objects
                .contains_key(&page_ids[later_branch * 50]));
        }

        // Inside the selected flat branch (branch 10), direct indexing loaded
        // only leaf 22 (page 523) and skipped its 49 sibling leaves.
        assert!(sparse.document.objects.contains_key(&page_ids[522]));
        assert!(!sparse.document.objects.contains_key(&page_ids[500]));
        assert!(!sparse.document.objects.contains_key(&page_ids[521]));
        assert!(!sparse.document.objects.contains_key(&page_ids[523]));
        assert!(!sparse.document.objects.contains_key(&page_ids[549]));
        assert!(
            sparse.document.objects.len() <= 20,
            "expected <= 20 objects for nested page 523, got {}",
            sparse.document.objects.len()
        );
    }

    #[test]
    fn indirect_kids_indirect_count_and_node_aliases_match_resolver() {
        let mut doc = Document::with_version("1.7");
        let root_pages_id = doc.new_object_id();

        // Branch 1: single-page `/Pages` wrapper behind an alias, tested under
        // parent where `declared_count == kids.len()`.
        let single_wrap_id = doc.new_object_id();
        let p1_real = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => single_wrap_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 300.into()],
            "Resources" => dictionary! {},
        });
        let p1_alias = doc.add_object(Object::Reference(p1_real));
        let single_kids_arr = doc.add_object(Object::Array(vec![Object::Reference(p1_alias)]));
        let single_kids_alias = doc.add_object(Object::Reference(single_kids_arr));
        let single_count_val = doc.add_object(Object::Integer(1));
        let single_count_alias = doc.add_object(Object::Reference(single_count_val));
        doc.set_object(
            single_wrap_id,
            dictionary! {
                "Type" => "Pages",
                "Parent" => root_pages_id,
                "Kids" => single_kids_alias,
                "Count" => single_count_alias,
            },
        );
        let single_wrap_alias = doc.add_object(Object::Reference(single_wrap_id));

        // Branch 2: 2 pages inside a sub-branch whose parent node has
        // `declared_count == kids.len() == 2` via `[sub_2_pages, empty_0_pages]`
        // forcing the direct-index -> prefix-walk fallback.
        let sub_two_parent_id = doc.new_object_id();
        let sub_two_id = doc.new_object_id();
        let p2 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => sub_two_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 300.into()],
            "Resources" => dictionary! {},
        });
        let p3 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => sub_two_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 300.into()],
            "Resources" => dictionary! {},
        });
        doc.set_object(
            sub_two_id,
            dictionary! {
                "Type" => "Pages",
                "Parent" => sub_two_parent_id,
                "Kids" => vec![Object::Reference(p2), Object::Reference(p3)],
                "Count" => 2,
            },
        );
        let empty_zero_id = doc.add_object(dictionary! {
            "Type" => "Pages",
            "Parent" => sub_two_parent_id,
            "Kids" => Vec::<Object>::new(),
            "Count" => 0,
        });
        let sub_two_parent_kids = doc.add_object(Object::Array(vec![
            Object::Reference(sub_two_id),
            Object::Reference(empty_zero_id),
        ]));
        let sub_two_parent_count = doc.add_object(Object::Integer(2));
        doc.set_object(
            sub_two_parent_id,
            dictionary! {
                "Type" => "Pages",
                "Parent" => root_pages_id,
                "Kids" => sub_two_parent_kids,
                "Count" => sub_two_parent_count,
            },
        );

        let root_kids = doc.add_object(Object::Array(vec![
            Object::Reference(single_wrap_alias),
            Object::Reference(sub_two_parent_id),
        ]));
        let root_count = doc.add_object(Object::Integer(3));
        doc.set_object(
            root_pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => root_kids,
                "Count" => root_count,
            },
        );
        let root_pages_alias = doc.add_object(Object::Reference(root_pages_id));
        let catalog_real = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => root_pages_alias,
        });
        let catalog_alias = doc.add_object(Object::Reference(catalog_real));
        doc.trailer.set("Root", catalog_alias);

        let bytes = save_pdf(&mut doc);
        let len = bytes.len() as u64;
        let eager = SourcePdf::open(&bytes[..], len).unwrap();
        let eager_resolver = PageTreeResolver::new(&eager.document).unwrap();

        for page_number in 1..=3 {
            let expected = eager_resolver
                .page_id(&eager.document, page_number)
                .unwrap();
            let (sparse, actual) = load_viewer_page_source(&bytes[..], len, page_number).unwrap();
            assert_eq!(actual, expected, "page {page_number} id mismatch");
            // Aliased leaf dictionary must resolve through `Document::get_dictionary`.
            let dict = sparse.document.get_dictionary(actual).unwrap();
            assert_eq!(dict.get(b"Type").unwrap().as_name().unwrap(), b"Page");
        }
        assert_eq!(
            load_viewer_page_source(&bytes[..], len, 1).unwrap().1,
            p1_alias
        );
    }

    #[test]
    fn wrong_counts_cycles_depth_and_bounds_fail_closed() {
        // 1. Out-of-bounds page numbers (0 and N+1) and empty tree.
        let (flat_bytes, _, _) = build_flat_pdf_with_padding(3, 64);
        assert!(load_viewer_page_source(&flat_bytes[..], flat_bytes.len() as u64, 0).is_err());
        assert!(load_viewer_page_source(&flat_bytes[..], flat_bytes.len() as u64, 4).is_err());

        {
            let mut doc = Document::with_version("1.7");
            let root = doc.add_object(dictionary! {
                "Type" => "Pages",
                "Kids" => Vec::<Object>::new(),
                "Count" => 0,
            });
            let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
            doc.trailer.set("Root", cat);
            let bytes = save_pdf(&mut doc);
            assert!(load_viewer_page_source(&bytes[..], bytes.len() as u64, 1).is_err());
        }

        // 2. Wrong count: child `/Count` exceeds parent `/Count` (root=2, A=5, B=1).
        {
            let mut doc = Document::with_version("1.7");
            let root = doc.new_object_id();
            let p1 = doc.add_object(dictionary! { "Type" => "Page", "Parent" => root });
            let p2 = doc.add_object(dictionary! { "Type" => "Page", "Parent" => root });
            let a = doc.add_object(dictionary! {
                "Type" => "Pages",
                "Parent" => root,
                "Kids" => vec![Object::Reference(p1)],
                "Count" => 5,
            });
            let b = doc.add_object(dictionary! {
                "Type" => "Pages",
                "Parent" => root,
                "Kids" => vec![Object::Reference(p2)],
                "Count" => 1,
            });
            doc.set_object(
                root,
                dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![Object::Reference(a), Object::Reference(b)],
                    "Count" => 2,
                },
            );
            let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
            doc.trailer.set("Root", cat);
            let bytes = save_pdf(&mut doc);
            assert!(load_viewer_page_source(&bytes[..], bytes.len() as u64, 1).is_err());
        }

        // 3. Wrong count: sum of all kids is less than declared `/Count` (root=5, A=2, B=2).
        {
            let mut doc = Document::with_version("1.7");
            let root = doc.new_object_id();
            let make_branch = |doc: &mut Document| {
                let b = doc.new_object_id();
                let p1 = doc.add_object(dictionary! { "Type" => "Page", "Parent" => b });
                let p2 = doc.add_object(dictionary! { "Type" => "Page", "Parent" => b });
                doc.set_object(
                    b,
                    dictionary! {
                        "Type" => "Pages",
                        "Parent" => root,
                        "Kids" => vec![Object::Reference(p1), Object::Reference(p2)],
                        "Count" => 2,
                    },
                );
                b
            };
            let a = make_branch(&mut doc);
            let b = make_branch(&mut doc);
            doc.set_object(
                root,
                dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![Object::Reference(a), Object::Reference(b)],
                    "Count" => 5,
                },
            );
            let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
            doc.trailer.set("Root", cat);
            let bytes = save_pdf(&mut doc);
            assert!(load_viewer_page_source(&bytes[..], bytes.len() as u64, 4).is_err());
            assert!(load_viewer_page_source(&bytes[..], bytes.len() as u64, 5).is_err());
        }

        // 4. Wrong count: sum of children exceeds parent `/Count` (root=5, A=3, B=3).
        {
            let mut doc = Document::with_version("1.7");
            let root = doc.new_object_id();
            let make_branch = |doc: &mut Document| {
                let b = doc.new_object_id();
                let kids: Vec<Object> = (0..3)
                    .map(|_| {
                        Object::Reference(
                            doc.add_object(dictionary! { "Type" => "Page", "Parent" => b }),
                        )
                    })
                    .collect();
                doc.set_object(
                    b,
                    dictionary! {
                        "Type" => "Pages",
                        "Parent" => root,
                        "Kids" => kids,
                        "Count" => 3,
                    },
                );
                b
            };
            let a = make_branch(&mut doc);
            let b = make_branch(&mut doc);
            doc.set_object(
                root,
                dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![Object::Reference(a), Object::Reference(b)],
                    "Count" => 5,
                },
            );
            let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
            doc.trailer.set("Root", cat);
            let bytes = save_pdf(&mut doc);
            assert!(load_viewer_page_source(&bytes[..], bytes.len() as u64, 4).is_err());
        }

        // 5. Direct cycle (`root -> root` under count == 1) and alias cycle (`root -> alias -> root`).
        for via_alias in [false, true] {
            let mut doc = Document::with_version("1.7");
            let root = doc.new_object_id();
            let kid = if via_alias {
                doc.add_object(Object::Reference(root))
            } else {
                root
            };
            doc.set_object(
                root,
                dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![Object::Reference(kid)],
                    "Count" => 1,
                },
            );
            let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
            doc.trailer.set("Root", cat);
            let bytes = save_pdf(&mut doc);
            let err = load_viewer_page_source(&bytes[..], bytes.len() as u64, 1)
                .err()
                .expect("cycle must fail closed");
            assert!(
                err.to_string().contains("cycle"),
                "expected cycle error, got: {err}"
            );
        }

        // 6. Prefix-walk sibling cycle (`root -> [root, p1]` with `/Count 2`).
        {
            let mut doc = Document::with_version("1.7");
            let root = doc.new_object_id();
            let p1 = doc.add_object(dictionary! { "Type" => "Page", "Parent" => root });
            doc.set_object(
                root,
                dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![Object::Reference(root), Object::Reference(p1)],
                    "Count" => 2,
                },
            );
            let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
            doc.trailer.set("Root", cat);
            let bytes = save_pdf(&mut doc);
            assert!(load_viewer_page_source(&bytes[..], bytes.len() as u64, 1).is_err());
        }

        // 7. Structural depth exceeding `PAGE_TREE_DEPTH_LIMIT` (256).
        {
            let mut doc = Document::with_version("1.7");
            let mut child_id = doc.add_object(dictionary! { "Type" => "Page" });
            for _ in 0..(PAGE_TREE_DEPTH_LIMIT + 4) {
                child_id = doc.add_object(dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![Object::Reference(child_id)],
                    "Count" => 1,
                });
            }
            let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => child_id });
            doc.trailer.set("Root", cat);
            let bytes = save_pdf(&mut doc);
            let err = load_viewer_page_source(&bytes[..], bytes.len() as u64, 1)
                .err()
                .expect("excessive depth must fail closed");
            assert!(
                err.to_string().contains("depth"),
                "expected depth error, got: {err}"
            );
        }

        // 8. Non-reference direct dict inside `/Kids` fails closed.
        {
            let mut doc = Document::with_version("1.7");
            let root = doc.add_object(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Dictionary(dictionary! { "Type" => "Page" })],
                "Count" => 1,
            });
            let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
            doc.trailer.set("Root", cat);
            let bytes = save_pdf(&mut doc);
            assert!(load_viewer_page_source(&bytes[..], bytes.len() as u64, 1).is_err());
        }
    }

    #[test]
    fn encrypted_pdf_is_refused_with_encrypted_error() {
        let mut doc = Document::with_version("1.7");
        let root_pages = doc.new_object_id();
        let page = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
        });
        doc.set_object(
            root_pages,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page)],
                "Count" => 1,
            },
        );
        let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root_pages });
        let encrypt = doc.add_object(dictionary! {
            "Filter" => "Standard",
            "V" => 1,
            "R" => 2,
            "P" => -4,
            "O" => Object::string_literal("01234567890123456789012345678901"),
            "U" => Object::string_literal("01234567890123456789012345678901"),
        });
        doc.trailer.set("Root", cat);
        doc.trailer.set("Encrypt", encrypt);
        let bytes = save_pdf(&mut doc);

        let err = load_viewer_page_source(&bytes[..], bytes.len() as u64, 1)
            .err()
            .expect("encrypted PDF must be refused");
        assert_eq!(
            err.downcast_ref::<NativeError>().map(|e| e.code),
            Some(NativeErrorCode::Encrypted)
        );

        // `/Encrypt null` is not encrypted and must succeed.
        doc.trailer.set("Encrypt", Object::Null);
        let plain_bytes = save_pdf(&mut doc);
        let (_, loaded_page) =
            load_viewer_page_source(&plain_bytes[..], plain_bytes.len() as u64, 1).unwrap();
        assert_eq!(loaded_page, page);
    }

    #[test]
    fn declined_pages_with_annots_or_group_preserve_keys_and_skip_heavy_loads() {
        let mut doc = Document::with_version("1.7");
        let root_pages = doc.new_object_id();

        let annot_ap = doc.add_object(Stream::new(
            dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 10.into(), 10.into()] },
            b"q 0 0 10 10 re f Q".to_vec(),
        ));
        let annot_dict = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Square",
            "Rect" => vec![0.into(), 0.into(), 10.into(), 10.into()],
            "AP" => dictionary! { "N" => annot_ap },
        });
        let annots_array = doc.add_object(Object::Array(vec![Object::Reference(annot_dict)]));
        let p1_content = doc.add_object(Stream::new(Dictionary::new(), b"q Q".to_vec()));
        let p1_font = doc.add_object(
            dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" },
        );
        let p1_resources = doc.add_object(dictionary! {
            "Font" => dictionary! { "F1" => p1_font },
        });
        let p1 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            "Annots" => annots_array,
            "Contents" => p1_content,
            "Resources" => p1_resources,
        });

        let p2_content = doc.add_object(Stream::new(Dictionary::new(), b"q Q".to_vec()));
        let p2_font = doc.add_object(
            dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Times-Roman" },
        );
        let p2_resources = doc.add_object(dictionary! {
            "Font" => dictionary! { "F2" => p2_font },
        });
        let p2_group = doc.add_object(dictionary! {
            "Type" => "Group",
            "S" => "Transparency",
            "CS" => "DeviceRGB",
            "K" => true,
        });
        let p2 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            "Group" => p2_group,
            "Contents" => p2_content,
            "Resources" => p2_resources,
        });

        let p3_content = doc.add_object(Stream::new(
            Dictionary::new(),
            b"q 0 0 10 10 re f Q".to_vec(),
        ));
        let p3_font = doc.add_object(
            dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Courier" },
        );
        let p3_resources = doc.add_object(dictionary! {
            "Font" => dictionary! { "F3" => p3_font },
        });
        let p3 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            "Contents" => p3_content,
            "Resources" => p3_resources,
        });

        doc.set_object(
            root_pages,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(p1), Object::Reference(p2), Object::Reference(p3)],
                "Count" => 3,
            },
        );
        let icc_profile = doc.add_object(Stream::new(dictionary! { "N" => 3 }, vec![0u8; 64]));
        let output_intent = doc.add_object(dictionary! {
            "Type" => "OutputIntent",
            "S" => "GTS_PDFA1",
            "DestOutputProfile" => icc_profile,
        });
        let ocg = doc.add_object(dictionary! { "Type" => "OCG", "Name" => "Layer1" });
        let oc_props = doc.add_object(dictionary! {
            "OCGs" => vec![Object::Reference(ocg)],
            "D" => dictionary! { "BaseState" => "ON", "OFF" => vec![Object::Reference(ocg)] },
        });
        let cat = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => root_pages,
            "OutputIntents" => vec![Object::Reference(output_intent)],
            "OCProperties" => oc_props,
        });
        doc.trailer.set("Root", cat);

        let bytes = save_pdf(&mut doc);
        let len = bytes.len() as u64;

        // Page 1 (/Annots): key preserved, heavy page & catalog aux objects skipped.
        let (s1, id1) = load_viewer_page_source(&bytes[..], len, 1).unwrap();
        assert_eq!(id1, p1);
        assert!(s1.document.get_dictionary(id1).unwrap().has(b"Annots"));
        assert!(s1.document.objects.contains_key(&annots_array));
        assert!(!s1.document.objects.contains_key(&annot_dict));
        assert!(!s1.document.objects.contains_key(&annot_ap));
        assert!(!s1.document.objects.contains_key(&p1_content));
        assert!(!s1.document.objects.contains_key(&p1_resources));
        assert!(!s1.document.objects.contains_key(&p1_font));
        assert!(!s1.document.objects.contains_key(&output_intent));
        assert!(!s1.document.objects.contains_key(&oc_props));

        // Page 2 (unsupported knockout /Group): group dict inspected, heavy objects skipped.
        let (s2, id2) = load_viewer_page_source(&bytes[..], len, 2).unwrap();
        assert_eq!(id2, p2);
        assert!(s2.document.get_dictionary(id2).unwrap().has(b"Group"));
        assert!(s2.document.objects.contains_key(&p2_group));
        assert!(!s2.document.objects.contains_key(&p2_content));
        assert!(!s2.document.objects.contains_key(&p2_resources));
        assert!(!s2.document.objects.contains_key(&p2_font));

        // Page 3 (clean): Contents, Resources, Font, OutputIntents, OCProperties loaded.
        let (s3, id3) = load_viewer_page_source(&bytes[..], len, 3).unwrap();
        assert_eq!(id3, p3);
        assert!(s3.document.objects.contains_key(&p3_content));
        assert!(s3.document.objects.contains_key(&p3_resources));
        assert!(s3.document.objects.contains_key(&p3_font));
        assert!(s3.document.objects.contains_key(&output_intent));
        assert!(s3.document.objects.contains_key(&icc_profile));
        assert!(s3.document.objects.contains_key(&oc_props));
        assert!(s3.document.objects.contains_key(&ocg));
        // ICC profile stream stays an unread skeleton.
        assert!(s3
            .document
            .get_object(icc_profile)
            .unwrap()
            .as_stream()
            .unwrap()
            .content
            .is_empty());
    }

    #[test]
    fn loads_font_dictionaries_and_descendant_skeletons_without_reading_binary_streams() {
        let mut doc = Document::with_version("1.7");
        let root_pages = doc.new_object_id();

        // Inherited simple font on root `/Pages` with large FontFile2 + ToUnicode + Encoding + Widths.
        let font_file2_payload: Vec<u8> = (0..(128 * 1024))
            .map(|i| ((i * 31 + 7) & 0xff) as u8)
            .collect();
        let font_file2_filter = doc.add_object(Object::Name(b"ASCIIHexDecode".to_vec()));
        let font_file2_len1 = doc.add_object(Object::Integer(font_file2_payload.len() as i64));
        let font_file2_id = doc.add_object(Stream::new(
            dictionary! {
                "Filter" => font_file2_filter,
                "Length1" => font_file2_len1,
            },
            font_file2_payload.clone(),
        ));
        let simple_bbox = doc.add_object(Object::Array(vec![
            0.into(),
            (-200).into(),
            1000.into(),
            800.into(),
        ]));
        let simple_desc = doc.add_object(dictionary! {
            "Type" => "FontDescriptor",
            "FontName" => "InheritedSans",
            "Flags" => 32,
            "FontBBox" => simple_bbox,
            "FontFile2" => font_file2_id,
        });
        let indirect_width_elem = doc.add_object(Object::Integer(556));
        let simple_widths = doc.add_object(Object::Array(vec![
            Object::Integer(278),
            Object::Reference(indirect_width_elem),
        ]));
        let enc_diffs = doc.add_object(Object::Array(vec![
            Object::Integer(65),
            Object::Name(b"A".to_vec()),
        ]));
        let simple_encoding = doc.add_object(dictionary! {
            "Type" => "Encoding",
            "BaseEncoding" => "WinAnsiEncoding",
            "Differences" => enc_diffs,
        });
        let simple_tounicode_payload = vec![b'U'; 32 * 1024];
        let simple_tounicode = doc.add_object(Stream::new(
            Dictionary::new(),
            simple_tounicode_payload.clone(),
        ));
        let inherited_font = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "TrueType",
            "BaseFont" => "InheritedSans",
            "FirstChar" => 65,
            "LastChar" => 66,
            "Widths" => simple_widths,
            "Encoding" => simple_encoding,
            "FontDescriptor" => simple_desc,
            "ToUnicode" => simple_tounicode,
        });
        let inherited_font_dict = doc.add_object(dictionary! { "FInherited" => inherited_font });
        let inherited_resources = doc.add_object(dictionary! { "Font" => inherited_font_dict });

        // Direct Type0 composite font on Page 1 with CIDFontType2, indirect W,
        // CIDToGIDMap stream, FontFile3 stream, ToUnicode stream, custom Encoding CMap stream.
        let font_file3_payload: Vec<u8> = (0..(128 * 1024))
            .map(|i| ((i * 17 + 3) & 0xff) as u8)
            .collect();
        let font_file3_id = doc.add_object(Stream::new(
            dictionary! { "Subtype" => "CIDFontType0C" },
            font_file3_payload.clone(),
        ));
        let cid_desc = doc.add_object(dictionary! {
            "Type" => "FontDescriptor",
            "FontName" => "CompositeSerif",
            "FontFile3" => font_file3_id,
        });
        let cid_sys_info = doc.add_object(dictionary! {
            "Registry" => Object::string_literal("Adobe"),
            "Ordering" => Object::string_literal("Identity"),
            "Supplement" => 0,
        });
        let w_sub_array = doc.add_object(Object::Array(vec![500.into(), 600.into()]));
        let cid_w = doc.add_object(Object::Array(vec![
            Object::Integer(1),
            Object::Reference(w_sub_array),
        ]));
        let cid_to_gid_payload: Vec<u8> = (0..(64 * 1024)).map(|i| (i & 0xff) as u8).collect();
        let cid_to_gid_id =
            doc.add_object(Stream::new(Dictionary::new(), cid_to_gid_payload.clone()));
        let cid_font = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "CIDFontType2",
            "BaseFont" => "CompositeSerif",
            "CIDSystemInfo" => cid_sys_info,
            "FontDescriptor" => cid_desc,
            "DW" => 1000,
            "W" => cid_w,
            "CIDToGIDMap" => cid_to_gid_id,
        });
        let descendants_arr = doc.add_object(Object::Array(vec![Object::Reference(cid_font)]));
        let type0_encoding_cmap = doc.add_object(Stream::new(
            dictionary! { "WMode" => 0 },
            vec![b'C'; 16 * 1024],
        ));
        let type0_tounicode = doc.add_object(Stream::new(Dictionary::new(), vec![b'T'; 16 * 1024]));
        let type0_font = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type0",
            "BaseFont" => "CompositeSerif",
            "Encoding" => type0_encoding_cmap,
            "DescendantFonts" => descendants_arr,
            "ToUnicode" => type0_tounicode,
        });

        // Self-cyclic font to verify font loader terminates cleanly.
        let cyclic_font = doc.new_object_id();
        doc.set_object(
            cyclic_font,
            dictionary! {
                "Type" => "Font",
                "Subtype" => "Type0",
                "DescendantFonts" => vec![Object::Reference(cyclic_font)],
            },
        );

        // Form XObject on Page 1 with its own `/Font` + `/FontFile` skeleton.
        let form_font_file = doc.add_object(Stream::new(
            dictionary! { "Length1" => 64, "Length2" => 64, "Length3" => 0 },
            vec![b'P'; 32 * 1024],
        ));
        let form_font_desc = doc.add_object(dictionary! {
            "Type" => "FontDescriptor",
            "FontName" => "FormType1",
            "FontFile" => form_font_file,
        });
        let form_font = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "FormType1",
            "FontDescriptor" => form_font_desc,
        });
        let form_xobj = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                "Resources" => dictionary! { "Font" => dictionary! { "FForm" => form_font } },
            },
            b"BT /FForm 12 Tf (hi) Tj ET".to_vec(),
        ));

        let p1_content = doc.add_object(Stream::new(
            Dictionary::new(),
            b"BT /FInherited 12 Tf (A) Tj /FCid 12 Tf <0001> Tj ET /Fm0 Do".to_vec(),
        ));
        let p1 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => p1_content,
            "Resources" => dictionary! {
                "Font" => dictionary! { "FCid" => type0_font, "FCyc" => cyclic_font },
                "XObject" => dictionary! { "Fm0" => form_xobj },
            },
        });

        // Distant Page 2 with its own font + 128 KB FontFile2 that must remain untouched.
        let other_font_file =
            doc.add_object(Stream::new(Dictionary::new(), vec![b'Z'; 128 * 1024]));
        let other_font_desc = doc.add_object(dictionary! {
            "Type" => "FontDescriptor",
            "FontName" => "Page2Only",
            "FontFile2" => other_font_file,
        });
        let other_font = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "TrueType",
            "BaseFont" => "Page2Only",
            "FontDescriptor" => other_font_desc,
        });
        let p2 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "FOther" => other_font } },
        });

        doc.set_object(
            root_pages,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(p1), Object::Reference(p2)],
                "Count" => 2,
                "Resources" => inherited_resources,
            },
        );
        let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root_pages });
        doc.trailer.set("Root", cat);

        let bytes = save_pdf(&mut doc);
        let len = bytes.len() as u64;
        let recording = RecordingSource::new(&bytes);

        let (sparse, page_id) = load_viewer_page_source(&recording, len, 1).unwrap();
        assert_eq!(page_id, p1);

        // Every font dictionary and metadata/skeleton target on Page 1 (direct,
        // inherited, descendant CIDFont, and Form XObject) must be loaded.
        for expected_id in [
            inherited_resources,
            inherited_font_dict,
            inherited_font,
            simple_widths,
            indirect_width_elem,
            simple_encoding,
            enc_diffs,
            simple_desc,
            simple_bbox,
            font_file2_id,
            font_file2_filter,
            font_file2_len1,
            simple_tounicode,
            type0_font,
            type0_encoding_cmap,
            type0_tounicode,
            descendants_arr,
            cid_font,
            cid_sys_info,
            cid_w,
            w_sub_array,
            cid_to_gid_id,
            cid_desc,
            font_file3_id,
            cyclic_font,
            form_xobj,
            form_font,
            form_font_desc,
            form_font_file,
        ] {
            assert!(
                sparse.document.objects.contains_key(&expected_id),
                "expected font/metadata object {expected_id:?} to be loaded"
            );
        }

        // Page 2's font graph must stay completely unloaded.
        assert!(!sparse.document.objects.contains_key(&p2));
        assert!(!sparse.document.objects.contains_key(&other_font));
        assert!(!sparse.document.objects.contains_key(&other_font_desc));
        assert!(!sparse.document.objects.contains_key(&other_font_file));

        // All binary streams must remain unread skeletons with empty `content`,
        // their interior bytes never fetched during dictionary loading, yet
        // readable on demand via `raw_stream`.
        for (stream_id, expected_bytes) in [
            (font_file2_id, font_file2_payload.as_slice()),
            (font_file3_id, font_file3_payload.as_slice()),
            (cid_to_gid_id, cid_to_gid_payload.as_slice()),
            (simple_tounicode, simple_tounicode_payload.as_slice()),
        ] {
            let stream = sparse
                .document
                .get_object(stream_id)
                .unwrap()
                .as_stream()
                .unwrap();
            assert!(
                stream.content.is_empty(),
                "stream {stream_id:?} must stay a skeleton during load"
            );
            let (_, start, stream_len) = sparse.stream_range(stream_id).unwrap();
            assert_eq!(stream_len, expected_bytes.len() as u64);
            // Interior past the initial 4 KB object-header parse window and
            // before the 64-byte `endstream` check must never have been read.
            let interior_start = start + (FIRST_WINDOW_BYTES as u64) + 1024;
            let interior_end = start + stream_len - 256;
            assert!(
                !recording.overlaps(interior_start, interior_end),
                "stream {stream_id:?} binary interior [{interior_start}..{interior_end}] was read eagerly"
            );
            // Demand range read returns exact payload.
            let loaded = sparse.raw_stream(stream_id, 256 * 1024).unwrap();
            assert_eq!(loaded, expected_bytes);
        }
    }

    #[test]
    fn sparse_viewer_load_outperforms_eager_session_on_large_nested_pdf() {
        let (bytes, _, _, page_ids) = build_nested_pdf(20, 50, true);
        let len = bytes.len() as u64;
        let target_page = 523_u32;

        let eager_rec = RecordingSource::new(&bytes);
        let eager_start = std::time::Instant::now();
        let mut session = ScanCleanupSourceSession::open(&eager_rec, len).unwrap();
        let eager_resolved = session.ensure_pages_loaded(&[target_page]).unwrap();
        let eager_elapsed = eager_start.elapsed();
        let eager_objects = session.source().document.objects.len();
        let eager_bytes = eager_rec.total_bytes_read();
        let eager_reads = eager_rec.read_count();

        let sparse_rec = RecordingSource::new(&bytes);
        let sparse_start = std::time::Instant::now();
        let (sparse, sparse_page_id) =
            load_viewer_page_source(&sparse_rec, len, target_page).unwrap();
        let sparse_elapsed = sparse_start.elapsed();
        let sparse_objects = sparse.document.objects.len();
        let sparse_bytes = sparse_rec.total_bytes_read();
        let sparse_reads = sparse_rec.read_count();

        assert_eq!(sparse_page_id, eager_resolved[0].1);
        assert_eq!(sparse_page_id, page_ids[(target_page - 1) as usize]);

        // Prove massive sparsity reduction in objects parsed and range I/O.
        assert!(
            sparse_objects * 25 < eager_objects,
            "expected >25x fewer objects: sparse={sparse_objects}, eager={eager_objects}"
        );
        assert!(
            sparse_bytes * 10 < eager_bytes,
            "expected >10x fewer bytes read: sparse={sparse_bytes}, eager={eager_bytes}"
        );
        assert!(
            sparse_reads * 10 < eager_reads,
            "expected >10x fewer range reads: sparse={sparse_reads}, eager={eager_reads}"
        );

        eprintln!(
            "viewer_source perf (1000-page nested, page {target_page}): \
             eager={{objs:{eager_objects}, reads:{eager_reads}, bytes:{eager_bytes}, time:{eager_elapsed:?}}} \
             sparse={{objs:{sparse_objects}, reads:{sparse_reads}, bytes:{sparse_bytes}, time:{sparse_elapsed:?}}}"
        );
    }

    #[test]
    fn compressed_object_streams_skip_unrelated_page_containers() {
        // Put pages 1..=20 in ObjStm 10 (with 32 KB padding) and pages 21..=40
        // in ObjStm 11 behind a PDF 1.5 cross-reference stream. Loading page 30
        // must never read ObjStm 10's byte range.
        let encode_objstm = |entries: &[(u32, String)]| -> (usize, Vec<u8>) {
            let mut header = String::new();
            let mut body = String::new();
            for (number, text) in entries {
                header.push_str(&format!("{number} {} ", body.len()));
                body.push_str(text);
                body.push('\n');
            }
            let first = header.len();
            let mut full = header.into_bytes();
            full.extend_from_slice(body.as_bytes());
            (first, full)
        };

        let mut pdf = b"%PDF-1.7\n".to_vec();
        let mut offsets: BTreeMap<u32, (u8, u64, u64)> = BTreeMap::new();

        // Direct objects: 1 = Catalog, 2 = Root /Pages, 3 = padding blob between ObjStms.
        let kids: String = (100..140u32)
            .map(|n| format!("{n} 0 R"))
            .collect::<Vec<_>>()
            .join(" ");
        for (num, body) in [
            (1u32, "<< /Type /Catalog /Pages 2 0 R >>".to_string()),
            (2u32, format!("<< /Type /Pages /Kids [{kids}] /Count 40 >>")),
        ] {
            offsets.insert(num, (1, pdf.len() as u64, 0));
            pdf.extend_from_slice(format!("{num} 0 obj\n{body}\nendobj\n").as_bytes());
        }

        // Leading spacer past `FIRST_WINDOW_BYTES` (4 KiB) so parsing catalog /
        // root `/Pages` never overlaps ObjStm A.
        offsets.insert(3, (1, pdf.len() as u64, 0));
        let lead_spacer = vec![b' '; 16 * 1024];
        pdf.extend_from_slice(
            format!("3 0 obj\n<< /Length {} >>\nstream\n", lead_spacer.len()).as_bytes(),
        );
        pdf.extend_from_slice(&lead_spacer);
        pdf.extend_from_slice(b"\nendstream\nendobj\n");

        let group_a: Vec<(u32, String)> = (100..120u32)
            .map(|n| {
                (
                    n,
                    format!(
                        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Marker (OBJSTM_A_{n}) >>"
                    ),
                )
            })
            .collect();
        let (first_a, mut data_a) = encode_objstm(&group_a);
        data_a.extend_from_slice(&vec![b' '; 32 * 1024]);
        let objstm_a_start = pdf.len() as u64;
        offsets.insert(10, (1, objstm_a_start, 0));
        pdf.extend_from_slice(
            format!(
                "10 0 obj\n<< /Type /ObjStm /N {} /First {first_a} /Length {} >>\nstream\n",
                group_a.len(),
                data_a.len()
            )
            .as_bytes(),
        );
        pdf.extend_from_slice(&data_a);
        pdf.extend_from_slice(b"\nendstream\nendobj\n");
        let objstm_a_end = pdf.len() as u64;

        // Trailing spacer past `TAIL_BYTES` (64 KiB) so the terminal `startxref`
        // tail read never reaches ObjStm A.
        offsets.insert(4, (1, pdf.len() as u64, 0));
        let trail_spacer = vec![b' '; 96 * 1024];
        pdf.extend_from_slice(
            format!("4 0 obj\n<< /Length {} >>\nstream\n", trail_spacer.len()).as_bytes(),
        );
        pdf.extend_from_slice(&trail_spacer);
        pdf.extend_from_slice(b"\nendstream\nendobj\n");

        let group_b: Vec<(u32, String)> = (120..140u32)
            .map(|n| {
                (
                    n,
                    format!(
                        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Marker (OBJSTM_B_{n}) >>"
                    ),
                )
            })
            .collect();
        let (first_b, data_b) = encode_objstm(&group_b);
        offsets.insert(11, (1, pdf.len() as u64, 0));
        pdf.extend_from_slice(
            format!(
                "11 0 obj\n<< /Type /ObjStm /N {} /First {first_b} /Length {} >>\nstream\n",
                group_b.len(),
                data_b.len()
            )
            .as_bytes(),
        );
        pdf.extend_from_slice(&data_b);
        pdf.extend_from_slice(b"\nendstream\nendobj\n");

        for (slot, (num, _)) in group_a.iter().enumerate() {
            offsets.insert(*num, (2, 10, slot as u64));
        }
        for (slot, (num, _)) in group_b.iter().enumerate() {
            offsets.insert(*num, (2, 11, slot as u64));
        }

        // Write cross-reference stream object 140.
        let xref_offset = pdf.len() as u64;
        offsets.insert(140, (1, xref_offset, 0));
        let size = 141u32;
        let mut xref_data = Vec::with_capacity((size as usize) * 7);
        for num in 0..size {
            let (kind, f2, f3) = offsets.get(&num).copied().unwrap_or((0, 0, 65535));
            xref_data.push(kind);
            xref_data.extend_from_slice(&(f2 as u32).to_be_bytes());
            xref_data.extend_from_slice(&(f3 as u16).to_be_bytes());
        }
        pdf.extend_from_slice(
            format!(
                "140 0 obj\n<< /Type /XRef /Size {size} /W [1 4 2] /Root 1 0 R /Length {} >>\nstream\n",
                xref_data.len()
            )
            .as_bytes(),
        );
        pdf.extend_from_slice(&xref_data);
        pdf.extend_from_slice(
            format!("\nendstream\nendobj\nstartxref\n{xref_offset}\n%%EOF\n").as_bytes(),
        );

        let len = pdf.len() as u64;
        let eager = SourcePdf::open(&pdf[..], len).unwrap();
        let expected_id = PageTreeResolver::new(&eager.document)
            .unwrap()
            .page_id(&eager.document, 30)
            .unwrap();
        assert_eq!(expected_id, (129, 0));

        let recording = RecordingSource::new(&pdf);
        let (sparse, page_id) = load_viewer_page_source(&recording, len, 30).unwrap();
        assert_eq!(page_id, expected_id);
        assert!(sparse.document.objects.contains_key(&(129, 0)));
        assert!(!sparse.document.objects.contains_key(&(100, 0)));
        assert!(!sparse.document.objects.contains_key(&(120, 0)));
        assert!(
            !recording.overlaps(objstm_a_start, objstm_a_end),
            "ObjStm A [{objstm_a_start}..{objstm_a_end}] for distant pages must never be read"
        );
    }

    #[test]
    fn viewer_text_annotation_metadata_loads_only_visible_active_appearances_sparsely() {
        let mut doc = Document::with_version("1.7");
        let root_pages_id = doc.new_object_id();

        let page_font = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
            "Encoding" => "WinAnsiEncoding",
        });
        let cmap_bytes = b"begincmap\n1 begincodespacerange <0000> <FFFF> endcodespacerange\n1 beginbfrange <0000> <FFFF> <0000> endbfrange\nendcmap";
        let mut cmap_stream = Stream::new(dictionary! {}, cmap_bytes.to_vec());
        let _ = cmap_stream.compress();
        let cmap_id = doc.add_object(cmap_stream);
        let cid_font = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "CIDFontType2",
            "BaseFont" => "AnnotCID",
            "DW" => 600,
        });
        let annot_font = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type0",
            "BaseFont" => "AnnotCID",
            "Encoding" => "Identity-H",
            "DescendantFonts" => vec![cid_font.into()],
            "ToUnicode" => cmap_id,
        });

        let mut nested_form = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 100.into(), 20.into()],
            },
            b"BT /FA 10 Tf 0 4 Td <0046006D> Tj ET".to_vec(),
        );
        let _ = nested_form.compress();
        let nested_form_id = doc.add_object(nested_form);

        let mut active_yes_stream = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 120.into(), 24.into()],
                "Resources" => dictionary! {
                    "Font" => dictionary! { "FA" => annot_font },
                    "XObject" => dictionary! { "Sub" => nested_form_id },
                },
            },
            b"BT /FA 12 Tf 4 6 Td <005900650073> Tj ET /Sub Do".to_vec(),
        );
        let _ = active_yes_stream.compress();
        let active_yes_id = doc.add_object(active_yes_stream);

        let padded_marker = |marker: &[u8], trailing: usize| {
            let mut buf = vec![b' '; 8192];
            buf[0..2].copy_from_slice(b"% ");
            buf.extend_from_slice(marker);
            buf.extend_from_slice(&vec![b' '; trailing]);
            buf
        };

        let unused_off_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 120.into(), 24.into()],
            },
            padded_marker(b"UNUSED_OFF_STATE_MARKER_", 4096),
        ));

        let rollover_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 120.into(), 24.into()],
            },
            padded_marker(b"UNUSED_ROLLOVER_MARKER_", 4096),
        ));

        let visible_widget_id = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "F" => 4,
            "Rect" => vec![72.into(), 600.into(), 192.into(), 624.into()],
            "AS" => "Yes",
            "AP" => dictionary! {
                "N" => dictionary! {
                    "Yes" => active_yes_id,
                    "Off" => unused_off_id,
                },
                "R" => rollover_id,
            },
        });

        let hidden_ap_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 100.into(), 20.into()],
            },
            padded_marker(b"HIDDEN_AP_MARKER_", 4096),
        ));
        let hidden_annot_id = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "FreeText",
            "F" => 2, // Hidden
            "Rect" => vec![72.into(), 550.into(), 172.into(), 570.into()],
            "AP" => dictionary! { "N" => hidden_ap_id },
        });
        let noview_annot_id = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "FreeText",
            "F" => 36, // Print | NoView
            "Rect" => vec![72.into(), 500.into(), 172.into(), 520.into()],
            "AP" => dictionary! { "N" => hidden_ap_id },
        });

        let mut page1_content = Stream::new(
            dictionary! {},
            b"BT /F1 12 Tf 72 720 Td (PageOne) Tj ET".to_vec(),
        );
        let _ = page1_content.compress();
        let page1_content_id = doc.add_object(page1_content);
        let page1_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => page_font } },
            "Contents" => page1_content_id,
            "Annots" => vec![visible_widget_id.into(), hidden_annot_id.into(), noview_annot_id.into()],
        });

        // 80 KiB trailing padding keeps all unread markers well before the
        // 64 KiB `TAIL_BYTES` startxref read window.
        let distant_content_id = doc.add_object(Stream::new(
            dictionary! {},
            padded_marker(b"DISTANT_PAGE_MARKER_", 80 * 1024),
        ));
        let page2_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => page_font } },
            "Contents" => distant_content_id,
        });

        doc.set_object(
            root_pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page1_id.into(), page2_id.into()],
                "Count" => 2,
            },
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => root_pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        let bytes = save_pdf(&mut doc);

        let unused_off_pos = find_subslice(&bytes, b"UNUSED_OFF_STATE_MARKER_").unwrap() as u64;
        let rollover_pos = find_subslice(&bytes, b"UNUSED_ROLLOVER_MARKER_").unwrap() as u64;
        let hidden_ap_pos = find_subslice(&bytes, b"HIDDEN_AP_MARKER_").unwrap() as u64;
        let distant_pos = find_subslice(&bytes, b"DISTANT_PAGE_MARKER_").unwrap() as u64;

        // Without annotation text, annotation dictionaries are not loaded at all.
        let rec_no_annot = RecordingSource::new(&bytes);
        let (pdf_no_annot, resolved_no_annot) =
            load_viewer_page_text_source(&rec_no_annot, bytes.len() as u64, 1, false).unwrap();
        assert_eq!(resolved_no_annot, page1_id);
        assert!(!pdf_no_annot
            .document
            .objects
            .contains_key(&visible_widget_id));

        // With annotation text, only visible active /AP /N metadata is loaded;
        // stream bodies remain unread skeletons and hidden/unselected/distant data is untouched.
        let rec = RecordingSource::new(&bytes);
        let (pdf, resolved_id) =
            load_viewer_page_text_source(&rec, bytes.len() as u64, 1, true).unwrap();
        assert_eq!(resolved_id, page1_id);
        assert!(pdf.document.objects.contains_key(&active_yes_id));
        assert!(pdf.document.objects.contains_key(&nested_form_id));
        assert!(pdf.document.objects.contains_key(&cmap_id));
        assert!(!pdf.document.objects.contains_key(&unused_off_id));
        assert!(!pdf.document.objects.contains_key(&rollover_id));
        assert!(!pdf.document.objects.contains_key(&hidden_ap_id));
        assert!(!pdf.document.objects.contains_key(&distant_content_id));
        assert!(pdf
            .document
            .get_object(page1_content_id)
            .unwrap()
            .as_stream()
            .unwrap()
            .content
            .is_empty());
        assert!(pdf
            .document
            .get_object(active_yes_id)
            .unwrap()
            .as_stream()
            .unwrap()
            .content
            .is_empty());
        assert!(pdf
            .document
            .get_object(nested_form_id)
            .unwrap()
            .as_stream()
            .unwrap()
            .content
            .is_empty());
        assert!(pdf
            .document
            .get_object(cmap_id)
            .unwrap()
            .as_stream()
            .unwrap()
            .content
            .is_empty());

        let opts = crate::viewer_text::TextOptions {
            include_marked_content: false,
            disable_normalization: true,
            text_box: crate::viewer_text::TextBox::Media,
            apply_actual_text: true,
            include_annotation_text: true,
            omit_unmapped_text: false,
            count_unmapped_glyphs: false,
            include_char_metrics: false,
        };
        let raw = crate::viewer_text::read_page_text(&pdf, resolved_id, &opts).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        let joined: String = json["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| {
                let s = e.get("str")?.as_str()?;
                let eol = e
                    .get("hasEOL")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                Some(if eol { format!("{s}\n") } else { s.to_string() })
            })
            .collect();
        assert_eq!(joined, "PageOne\nYesFm");
        assert!(!rec.overlaps(unused_off_pos, unused_off_pos + 24));
        assert!(!rec.overlaps(rollover_pos, rollover_pos + 23));
        assert!(!rec.overlaps(hidden_ap_pos, hidden_ap_pos + 17));
        assert!(!rec.overlaps(distant_pos, distant_pos + 20));
    }

    #[test]
    fn viewer_text_real_annotation_fixtures_match_pdfjs_catalog_and_ocr_probe_contract() {
        let fixtures_root =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
        let opts = crate::viewer_text::TextOptions {
            include_marked_content: false,
            disable_normalization: true,
            text_box: crate::viewer_text::TextBox::Media,
            apply_actual_text: true,
            include_annotation_text: true,
            omit_unmapped_text: false,
            count_unmapped_glyphs: false,
            include_char_metrics: false,
        };
        let expected: &[(&str, u32, &str)] = &[
            (
                "electron/generated-text.pdf",
                1,
                "Hello Arabic world\nOther\nSome more text\nПервый\nFirst text box\nSecond text box",
            ),
            (
                "electron/interop/stock-pdfjs-save-of-synthetic.pdf",
                1,
                "EVB annotation interoperability corpus\nAll annotation dictionaries below use fixed identities and dates.\neditable text box\nhighlight\nsquare shape\nStock-authored annotation editor",
            ),
            (
                "electron/interop/synthetic-annotation-interoperability.pdf",
                1,
                "EVB annotation interoperability corpus\nAll annotation dictionaries below use fixed identities and dates.\neditable text box\nhighlight\nsquare shape",
            ),
            ("electron/pdf-preservation/forms.pdf", 1, "VISIBLE"),
            ("electron/pdf-preservation/forms.pdf", 2, "REMOVED-SECRET"),
            ("electron/pdf-preservation/shared-field.pdf", 1, "SHARED-VALUE"),
            ("electron/pdf-preservation/shared-field.pdf", 2, "SHARED-VALUE"),
            ("electron/pdf-preservation/signed.pdf", 1, ""),
            ("electron/semtext/short-hebrew.pdf", 1, "הַקְּדֻשָּׁה וְהַטָּהֳרָה"),
            ("electron/semtext/malformed.pdf", 1, "Foreign text"),
            ("electron/semtext/asymmetric-frame.pdf", 1, "Asymmetric frame"),
            ("electron/semtext/compact.pdf", 1, "W"),
            (
                "electron/freetext-lifecycle-test.pdf",
                1,
                "FreeText Lifecycle Test\nThis PDF contains reachable FreeText and Popup annotations.",
            ),
            ("pdf-raster/policy.pdf", 1, ""),
            ("pdf-raster/signed-crop.pdf", 1, ""),
        ];

        for &(rel, page_no, want_text) in expected {
            let bytes = std::fs::read(fixtures_root.join(rel)).unwrap();
            let (pdf, page_id) =
                load_viewer_page_text_source(bytes.as_slice(), bytes.len() as u64, page_no, true)
                    .unwrap();
            let raw = crate::viewer_text::read_page_text(&pdf, page_id, &opts).unwrap();
            assert_ne!(
                raw, b"null",
                "expected non-null extraction for {rel}#p{page_no}"
            );
            let json: serde_json::Value = serde_json::from_slice(&raw).unwrap();
            let got: String = json["items"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|e| {
                    let s = e.get("str")?.as_str()?;
                    let eol = e
                        .get("hasEOL")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false);
                    Some(if eol { format!("{s}\n") } else { s.to_string() })
                })
                .collect();
            assert_eq!(got, want_text, "text mismatch for {rel}#p{page_no}");
            if rel == "electron/semtext/short-hebrew.pdf" {
                let item = &json["items"][0];
                assert_eq!(item["dir"], "rtl");
                assert_eq!(item["actualText"], true);
            }
        }
    }

    #[test]
    fn range_cache_coalesces_overlapping_reads_and_enforces_byte_and_span_bounds() {
        use crate::pdf_source::range_cache::{
            RangeCacheSource, RANGE_CACHE_MAX_BYTES, RANGE_CACHE_MAX_SINGLE_SPAN_BYTES,
            RANGE_CACHE_MAX_SPANS,
        };

        let payload: Vec<u8> = (0..(512 * 1024))
            .map(|i| ((i * 31 + 7) & 0xff) as u8)
            .collect();
        let rec = RecordingSource::new(&payload);
        let cached = RangeCacheSource::new(&rec);

        // Read [0..4096), then overlapping [2048..6144): only [4096..6144) hits host.
        let mut a = vec![0u8; 4096];
        cached.read_at(0, &mut a).unwrap();
        assert_eq!(a, payload[0..4096]);
        assert_eq!(rec.read_count(), 1);
        assert_eq!(rec.total_bytes_read(), 4096);

        let mut b = vec![0u8; 4096];
        cached.read_at(2048, &mut b).unwrap();
        assert_eq!(b, payload[2048..6144]);
        assert_eq!(rec.read_count(), 2);
        assert_eq!(rec.total_bytes_read(), 6144);

        // Full hit inside merged [0..6144): zero host reads.
        let mut c = vec![0u8; 1024];
        cached.read_at(1000, &mut c).unwrap();
        assert_eq!(c, payload[1000..2024]);
        assert_eq!(rec.read_count(), 2);

        // Cached prefix returns contiguous cached bytes without host reads.
        let prefix = cached.cached_prefix(500, 4096).unwrap();
        assert_eq!(prefix, payload[500..4596]);
        assert_eq!(rec.read_count(), 2);

        // Out-of-bounds read returns an error and never poisons the cache.
        let before_bytes = cached.cached_bytes();
        let mut oob = vec![0xAAu8; 256];
        assert!(cached.read_at(payload.len() as u64, &mut oob).is_err());
        assert!(cached.read_at(u64::MAX - 8, &mut oob).is_err());
        assert_eq!(cached.cached_bytes(), before_bytes);

        // Large (>64 KiB) read bypasses cache insertion so it never evicts metadata.
        let mut big = vec![0u8; RANGE_CACHE_MAX_SINGLE_SPAN_BYTES + 4096];
        cached.read_at(128 * 1024, &mut big).unwrap();
        assert_eq!(big, payload[128 * 1024..128 * 1024 + big.len()]);
        assert!(cached.cached_bytes() <= RANGE_CACHE_MAX_BYTES);

        // Flood with 100 disjoint 8 KiB reads and verify strict byte + span bounds.
        let mut chunk = vec![0u8; 8 * 1024];
        for i in 0..100u64 {
            let off = (i * 4096) % ((payload.len() - chunk.len()) as u64);
            cached.read_at(off, &mut chunk).unwrap();
            assert_eq!(chunk, payload[off as usize..off as usize + chunk.len()]);
            assert!(cached.cached_bytes() <= RANGE_CACHE_MAX_BYTES);
            assert!(cached.cached_spans() <= RANGE_CACHE_MAX_SPANS);
        }
    }

    #[test]
    fn load_viewer_image_source_skips_fonts_contents_and_sibling_xobjects() {
        let mut doc = Document::with_version("1.7");
        let root_pages = doc.new_object_id();

        // Heavy unrelated font + sibling image + content stream + indirect geometry on Page 1.
        let unrelated_font_file =
            doc.add_object(Stream::new(Dictionary::new(), vec![b'F'; 32 * 1024]));
        let unrelated_font_desc = doc.add_object(dictionary! {
            "Type" => "FontDescriptor",
            "FontName" => "UnrelatedFont",
            "FontFile2" => unrelated_font_file,
        });
        let unrelated_font = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "TrueType",
            "BaseFont" => "UnrelatedFont",
            "FontDescriptor" => unrelated_font_desc,
        });
        let sibling_img = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 4,
                "Height" => 4,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
            },
            vec![42u8; 48],
        ));
        let ext_gs = doc.add_object(dictionary! { "Type" => "ExtGState", "ca" => 1.0 });
        let media_box = doc.add_object(Object::Array(vec![
            0.into(),
            0.into(),
            200.into(),
            200.into(),
        ]));

        // Target image inside a Form XObject with Indexed stream palette + 8-bit SMask.
        let palette_stream = doc.add_object(Stream::new(
            Dictionary::new(),
            vec![10, 20, 30, 200, 150, 100],
        ));
        let smask = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 2,
                "Height" => 1,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            vec![64, 192],
        ));
        let target_img = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 2,
                "Height" => 1,
                "ColorSpace" => Object::Array(vec![
                    Object::Name(b"Indexed".to_vec()),
                    Object::Name(b"DeviceRGB".to_vec()),
                    Object::Integer(1),
                    Object::Reference(palette_stream),
                ]),
                "BitsPerComponent" => 8,
                "SMask" => smask,
            },
            vec![0, 1],
        ));
        let form = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "ImTarget" => target_img, "ImSib2" => sibling_img },
                    "Font" => dictionary! { "FForm" => unrelated_font },
                },
            },
            b"/ImTarget Do".to_vec(),
        ));
        let content = doc.add_object(Stream::new(Dictionary::new(), b"/Fm0 Do".to_vec()));
        let p1 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => media_box,
            "Contents" => content,
            "Resources" => dictionary! {
                "Font" => dictionary! { "F0" => unrelated_font },
                "ExtGState" => dictionary! { "GS0" => ext_gs },
                "XObject" => dictionary! { "Fm0" => form, "ImSib" => sibling_img },
            },
        });
        doc.set_object(
            root_pages,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(p1)],
                "Count" => 1,
            },
        );
        let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root_pages });
        doc.trailer.set("Root", cat);

        let bytes = save_pdf(&mut doc);
        let len = bytes.len() as u64;

        let img_rec = RecordingSource::new(&bytes);
        let (img_pdf, page_id) =
            load_viewer_image_source(RangeCacheSource::new(&img_rec), len, 1, b"Fm0/ImTarget")
                .unwrap();
        assert_eq!(page_id, p1);
        assert!(img_pdf.document.objects.contains_key(&target_img));
        assert!(img_pdf.document.objects.contains_key(&smask));
        assert!(img_pdf.document.objects.contains_key(&palette_stream));
        assert!(!img_pdf.document.objects.contains_key(&content));
        assert!(!img_pdf.document.objects.contains_key(&unrelated_font));
        assert!(!img_pdf.document.objects.contains_key(&unrelated_font_desc));
        assert!(!img_pdf.document.objects.contains_key(&unrelated_font_file));
        assert!(!img_pdf.document.objects.contains_key(&sibling_img));
        assert!(!img_pdf.document.objects.contains_key(&ext_gs));
        assert!(!img_pdf.document.objects.contains_key(&media_box));

        // Full op 53 decode matches expected RGBA8.
        let decode_rec = RecordingSource::new(&bytes);
        let mut rgba = Vec::new();
        let report = crate::viewer_resources::images::decode_page_image(
            &decode_rec,
            len,
            br#"{"pageNumber":1,"resource":"Fm0/ImTarget"}"#,
            &mut rgba,
        )
        .unwrap();
        assert!(matches!(
            report,
            crate::viewer_resources::images::DecodePageImageReport::Decoded {
                width: 2,
                height: 1,
                has_alpha: true,
                ..
            }
        ));
        assert_eq!(rgba, vec![10, 20, 30, 64, 200, 150, 100, 192]);
    }

    #[test]
    fn load_viewer_image_source_handles_inherited_resources_named_cs_and_group_rules() {
        let mut doc = Document::with_version("1.7");
        let root_pages = doc.new_object_id();

        let null_res = doc.add_object(Object::Null);
        let palette_stream =
            doc.add_object(Stream::new(Dictionary::new(), vec![1, 2, 3, 250, 240, 230]));
        let named_base = doc.add_object(Object::Name(b"DeviceRGB".to_vec()));
        let named_indexed = doc.add_object(Object::Array(vec![
            Object::Name(b"Indexed".to_vec()),
            Object::Name(b"BaseRGB".to_vec()),
            Object::Integer(1),
            Object::Reference(palette_stream),
        ]));
        let img = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 2,
                "Height" => 1,
                "ColorSpace" => "IdxNamed",
                "BitsPerComponent" => 8,
            },
            vec![0, 1],
        ));
        let inherited_res = doc.add_object(dictionary! {
            "ColorSpace" => dictionary! {
                "BaseRGB" => named_base,
                "IdxNamed" => named_indexed,
            },
            "XObject" => dictionary! { "Im0" => img },
        });
        let annot = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "Rect" => vec![0.into(), 0.into(), 10.into(), 10.into()],
        });
        let supported_group = doc.add_object(dictionary! {
            "Type" => "Group",
            "S" => "Transparency",
            "CS" => "DeviceRGB",
        });
        let knockout_group = doc.add_object(dictionary! {
            "Type" => "Group",
            "S" => "Transparency",
            "CS" => "DeviceRGB",
            "K" => true,
        });

        // Page 1: indirect `/Resources null` falls through to ancestor `/Pages` `/Resources`
        // and carries a supported Transparency `/Group`.
        let p1 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "Resources" => null_res,
            "Group" => supported_group,
        });
        // Page 2: carries non-empty `/Annots`, must decline like `PageRead::Paint`.
        let p2 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "Annots" => vec![Object::Reference(annot)],
        });
        // Page 3: carries unsupported knockout `/Group`, must decline like `PageRead::Paint`.
        let p3 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "Group" => knockout_group,
        });
        doc.set_object(
            root_pages,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(p1), Object::Reference(p2), Object::Reference(p3)],
                "Count" => 3,
                "Resources" => inherited_res,
            },
        );
        let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root_pages });
        doc.trailer.set("Root", cat);

        let bytes = save_pdf(&mut doc);
        let len = bytes.len() as u64;

        let mut rgba = Vec::new();
        let report = crate::viewer_resources::images::decode_page_image(
            bytes.as_slice(),
            len,
            br#"{"pageNumber":1,"resource":"Im0"}"#,
            &mut rgba,
        )
        .unwrap();
        assert!(matches!(
            report,
            crate::viewer_resources::images::DecodePageImageReport::Decoded {
                width: 2,
                height: 1,
                ..
            }
        ));
        assert_eq!(rgba, vec![1, 2, 3, 255, 250, 240, 230, 255]);

        // Pages 2 (/Annots) and 3 (knockout /Group) decline without loading the image.
        for page_num in [2u32, 3u32] {
            let (declined_pdf, _) =
                load_viewer_image_source(bytes.as_slice(), len, page_num, b"Im0").unwrap();
            assert!(!declined_pdf.document.objects.contains_key(&img));
            let mut declined_rgba = Vec::new();
            let declined_report = crate::viewer_resources::images::decode_page_image(
                bytes.as_slice(),
                len,
                format!(r#"{{"pageNumber":{page_num},"resource":"Im0"}}"#).as_bytes(),
                &mut declined_rgba,
            )
            .unwrap();
            assert!(matches!(
                declined_report,
                crate::viewer_resources::images::DecodePageImageReport::Unsupported { .. }
            ));
            assert!(declined_rgba.is_empty());
        }
    }

    #[test]
    fn range_cache_coalesces_small_island_gaps_and_reuses_copy_range_prefixes() {
        use crate::pdf_source::range_cache::{
            RangeCacheSource, RANGE_CACHE_MAX_BYTES, RANGE_CACHE_MAX_SPANS,
        };

        let payload: Vec<u8> = (0..(128 * 1024))
            .map(|i| ((i * 53 + 11) & 0xff) as u8)
            .collect();
        let rec = RecordingSource::new(&payload);
        let cached = RangeCacheSource::new(&rec);

        // Prime a tiny 64-byte interior span (simulating an `endstream` probe).
        let mut probe = vec![0u8; 64];
        cached.read_at(2048, &mut probe).unwrap();
        assert_eq!(probe, payload[2048..2112]);
        assert_eq!(rec.read_count(), 1);

        // Reading [1024..5120) must coalesce over the 64-byte island in 1 host read
        // instead of splitting into 2 round-trips, and never read outside [1024..5120).
        let mut win = vec![0u8; 4096];
        cached.read_at(1024, &mut win).unwrap();
        assert_eq!(win, payload[1024..5120]);
        assert_eq!(rec.read_count(), 2);
        assert!(!rec.overlaps(0, 1024));
        assert!(!rec.overlaps(5120, payload.len() as u64));

        // copy_range fully inside cached [1024..5120): 0 host reads.
        let mut copied = Vec::new();
        cached.copy_range(1500, 2000, &mut copied).unwrap();
        assert_eq!(copied, payload[1500..3500]);
        assert_eq!(rec.read_count(), 2);

        // copy_range starting inside cached [1024..5120) and extending to 12000:
        // writes cached prefix [2000..5120) and reads only uncovered tail [5120..12000).
        let bytes_before = rec.total_bytes_read();
        let mut partial = Vec::new();
        cached.copy_range(2000, 10_000, &mut partial).unwrap();
        assert_eq!(partial, payload[2000..12_000]);
        assert_eq!(rec.read_count(), 3);
        assert_eq!(rec.total_bytes_read() - bytes_before, 12_000 - 5120);

        // Bounds remain strictly enforced.
        assert!(cached.cached_bytes() <= RANGE_CACHE_MAX_BYTES);
        assert!(cached.cached_spans() <= RANGE_CACHE_MAX_SPANS);
    }

    #[test]
    fn viewer_text_skips_font_programs_image_aux_and_shadowed_resources_and_op54_op55_are_request_scoped(
    ) {
        let mut doc = Document::with_version("1.7");
        let root_pages = doc.new_object_id();

        let font_file_marker = b"FONT_FILE_SECRET_PAYLOAD_0123456789";
        let mut ff_bytes = vec![b'F'; 16 * 1024];
        ff_bytes[8 * 1024..8 * 1024 + font_file_marker.len()].copy_from_slice(font_file_marker);
        let font_file = doc.add_object(Stream::new(dictionary! { "Length1" => 16384 }, ff_bytes));
        let font_desc = doc.add_object(dictionary! {
            "Type" => "FontDescriptor",
            "FontName" => "TestEmbedded",
            "Flags" => 32,
            "Ascent" => 750,
            "Descent" => -200,
            "FontBBox" => vec![0.into(), (-200).into(), 1000.into(), 800.into()],
            "FontFile2" => font_file,
        });
        let font = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "TrueType",
            "BaseFont" => "TestEmbedded",
            "FirstChar" => 32,
            "LastChar" => 126,
            "Widths" => vec![Object::Integer(500); 95],
            "Encoding" => "WinAnsiEncoding",
            "FontDescriptor" => font_desc,
        });

        let smask_marker = b"IMAGE_SMASK_SECRET_PAYLOAD_987654321";
        let mut smask_bytes = vec![b'S'; 16 * 1024];
        smask_bytes[8 * 1024..8 * 1024 + smask_marker.len()].copy_from_slice(smask_marker);
        let smask = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 8,
                "Height" => 8,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            smask_bytes,
        ));
        let icc_marker = b"ICC_PROFILE_SECRET_PAYLOAD_ABCDEFGH";
        let mut icc_bytes = vec![b'I'; 16 * 1024];
        icc_bytes[8 * 1024..8 * 1024 + icc_marker.len()].copy_from_slice(icc_marker);
        let icc = doc.add_object(Stream::new(
            dictionary! { "N" => 3, "Alternate" => "DeviceRGB" },
            icc_bytes,
        ));
        let img = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 8,
                "Height" => 8,
                "ColorSpace" => vec![Object::Name(b"ICCBased".to_vec()), Object::Reference(icc)],
                "BitsPerComponent" => 8,
                "SMask" => smask,
            },
            vec![0x11u8; 16 * 1024],
        ));

        let shadowed_marker = b"SHADOWED_ANCESTOR_RES_SECRET_XYZ";
        let mut shadowed_bytes = vec![b'X'; 16 * 1024];
        shadowed_bytes[8 * 1024..8 * 1024 + shadowed_marker.len()].copy_from_slice(shadowed_marker);
        let shadowed_stream = doc.add_object(Stream::new(Dictionary::new(), shadowed_bytes));
        let shadowed_res = doc.add_object(dictionary! {
            "XObject" => dictionary! { "Unused" => shadowed_stream },
        });

        let annot_marker = b"ANNOT_SECRET_WHEN_DISABLED";
        let annot = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "Rect" => vec![10.into(), 10.into(), 40.into(), 40.into()],
            "Contents" => Object::string_literal(annot_marker.to_vec()),
        });
        let annots_arr = doc.add_object(Object::Array(vec![Object::Reference(annot)]));

        let content = doc.add_object(Stream::new(
            Dictionary::new(),
            b"q 64 0 0 64 0 0 cm /Im0 Do Q BT /F1 12 Tf 72 720 Td (Hello sparse text) Tj ET"
                .to_vec(),
        ));
        let page_res = doc.add_object(dictionary! {
            "Font" => dictionary! { "F1" => font },
            "XObject" => dictionary! { "Im0" => img },
        });
        let page1 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => content,
            "Resources" => page_res,
            "Annots" => annots_arr,
        });
        let _tail_spacer = doc.add_object(Stream::new(Dictionary::new(), vec![b' '; 72 * 1024]));
        doc.set_object(
            root_pages,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page1)],
                "Count" => 1,
                "Resources" => shadowed_res,
            },
        );
        let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root_pages });
        doc.trailer.set("Root", cat);

        let bytes = save_pdf(&mut doc);
        let len = bytes.len() as u64;

        let ff_pos = find_subslice(&bytes, font_file_marker).unwrap() as u64;
        let smask_pos = find_subslice(&bytes, smask_marker).unwrap() as u64;
        let icc_pos = find_subslice(&bytes, icc_marker).unwrap() as u64;
        let shadowed_pos = find_subslice(&bytes, shadowed_marker).unwrap() as u64;

        let (text_pdf, text_page_id) =
            load_viewer_page_text_source(bytes.as_slice(), len, 1, false).unwrap();
        assert_eq!(text_page_id, page1);
        assert!(!text_pdf.document.objects.contains_key(&font_file));
        assert!(!text_pdf.document.objects.contains_key(&smask));
        assert!(!text_pdf.document.objects.contains_key(&icc));
        assert!(!text_pdf.document.objects.contains_key(&shadowed_res));
        assert!(!text_pdf.document.objects.contains_key(&annots_arr));
        assert!(!text_pdf.document.objects.contains_key(&annot));

        let rec_text = RecordingSource::new(&bytes);
        let text_out = read_viewer_data(
            &rec_text,
            len,
            br#"{"kind":"text","pageNumber":1,"options":{}}"#,
        )
        .unwrap();
        let text_json: serde_json::Value = serde_json::from_slice(&text_out).unwrap();
        assert_eq!(text_json["kind"], "text");
        assert_eq!(text_json["content"]["items"][0]["str"], "Hello sparse text");
        assert!(!rec_text.overlaps(ff_pos, ff_pos + font_file_marker.len() as u64));
        assert!(!rec_text.overlaps(smask_pos, smask_pos + smask_marker.len() as u64));
        assert!(!rec_text.overlaps(icc_pos, icc_pos + icc_marker.len() as u64));
        assert!(!rec_text.overlaps(shadowed_pos, shadowed_pos + shadowed_marker.len() as u64));

        // Request-scoped isolation: a second op54 call performs its own fresh host reads.
        let rec_doc1 = RecordingSource::new(&bytes);
        let doc1 = read_viewer_data(&rec_doc1, len, br#"{"kind":"document"}"#).unwrap();
        let rec_doc2 = RecordingSource::new(&bytes);
        let doc2 = read_viewer_data(&rec_doc2, len, br#"{"kind":"document"}"#).unwrap();
        assert_eq!(doc1, doc2);
        assert_eq!(rec_doc1.read_count(), rec_doc2.read_count());
        assert!(rec_doc2.read_count() > 0);
        assert!(
            rec_doc1.read_count() <= 4,
            "cached document query should need at most 4 reads, got {}",
            rec_doc1.read_count()
        );

        let rec_slice = RecordingSource::new(&bytes);
        let slice_bytes =
            read_viewer_slice(&rec_slice, len, 1, br#"{"intent":"display"}"#).unwrap();
        let slice_doc = Document::load_mem(&slice_bytes).unwrap();
        assert_eq!(slice_doc.get_pages().len(), 1);
        assert!(
            !rec_slice.overlaps(shadowed_pos, shadowed_pos + shadowed_marker.len() as u64),
            "op55 must not read shadowed ancestor resources"
        );
    }

    fn build_xref_compat_pdf(
        overrides: &[(u32, u16, Option<u64>, &str)],
        root_ref: &str,
        xref_stream: bool,
        xref_header: Option<&str>,
    ) -> Vec<u8> {
        let mut objects: BTreeMap<u32, (u16, Option<u64>, &str)> = BTreeMap::from([
            (1, (0, None, "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj")),
            (2, (0, None, "2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj")),
            (
                3,
                (
                    0,
                    None,
                    "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj",
                ),
            ),
            (4, (0, None, "4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj")),
            (
                5,
                (
                    0,
                    None,
                    "5 0 obj\n<< /Length 35 >>\nstream\nBT /F1 12 Tf 10 50 Td (Hello) Tj ET\nendstream\nendobj",
                ),
            ),
        ]);
        for &(num, gen, off, raw) in overrides {
            objects.insert(num, (gen, off, raw));
        }
        let mut pdf = b"%PDF-1.7\n".to_vec();
        let mut offsets: BTreeMap<u32, (u64, u16)> = BTreeMap::new();
        let max_num = *objects.keys().max().unwrap_or(&0);
        for (&num, &(gen, override_off, raw)) in &objects {
            offsets.insert(num, (override_off.unwrap_or(pdf.len() as u64), gen));
            pdf.extend_from_slice(raw.as_bytes());
            pdf.push(b'\n');
        }
        let xref_offset = pdf.len() as u64;
        if !xref_stream {
            pdf.extend_from_slice(
                format!("xref\n0 {}\n0000000000 65535 f \n", max_num + 1).as_bytes(),
            );
            for num in 1..=max_num {
                if let Some(&(off, gen)) = offsets.get(&num) {
                    pdf.extend_from_slice(format!("{off:010} {gen:05} n \n").as_bytes());
                } else {
                    pdf.extend_from_slice(b"0000000000 65535 f \n");
                }
            }
            pdf.extend_from_slice(
                format!(
                    "trailer\n<< /Size {} /Root {root_ref} >>\nstartxref\n{xref_offset}\n%%EOF\n",
                    max_num + 1
                )
                .as_bytes(),
            );
        } else {
            let xref_num = max_num + 1;
            let size = xref_num + 1;
            let mut rows = Vec::with_capacity((size as usize) * 7);
            for num in 0..size {
                let (kind, off, gen) = if num == xref_num {
                    (1_u8, xref_offset as u32, 0_u16)
                } else if let Some(&(off, gen)) = offsets.get(&num) {
                    (1, off as u32, gen)
                } else {
                    (0, 0, 65535)
                };
                rows.push(kind);
                rows.extend_from_slice(&off.to_be_bytes());
                rows.extend_from_slice(&gen.to_be_bytes());
            }
            let header = xref_header
                .map(str::to_string)
                .unwrap_or_else(|| format!("{xref_num} 0 obj"));
            pdf.extend_from_slice(
                format!(
                    "{header}\n<< /Type /XRef /Size {size} /W [1 4 2] /Root {root_ref} /Length {} >>\nstream\n",
                    rows.len()
                )
                .as_bytes(),
            );
            pdf.extend_from_slice(&rows);
            pdf.extend_from_slice(
                format!("\nendstream\nendobj\nstartxref\n{xref_offset}\n%%EOF\n").as_bytes(),
            );
        }
        pdf
    }

    fn assert_viewer_reads_hello(pdf: &[u8], label: &str) {
        let len = pdf.len() as u64;
        let query = |req: &[u8]| -> serde_json::Value {
            let raw = read_viewer_data(pdf, len, req).unwrap_or_else(|e| {
                panic!("{label}: op54 {} failed: {e}", String::from_utf8_lossy(req))
            });
            serde_json::from_slice(&raw).unwrap()
        };
        assert_eq!(
            query(br#"{"kind":"document"}"#)["pageCount"],
            1,
            "{label}: pageCount"
        );
        assert_eq!(
            query(br#"{"kind":"page","pageNumber":1}"#)["view"],
            serde_json::json!([0.0, 0.0, 200.0, 100.0]),
            "{label}: view"
        );
        assert_eq!(
            query(br#"{"kind":"text","pageNumber":1,"options":{"includeMarkedContent":false,"disableNormalization":false,"includeAnnotationText":false}}"#)
                ["content"]["items"][0]["str"],
            "Hello",
            "{label}: text"
        );
        assert_eq!(
            query(br#"{"kind":"annotations","pageNumber":1,"intent":"display"}"#)["kind"],
            "annotations",
            "{label}: annotations"
        );
        let slice = read_viewer_slice(pdf, len, 1, br#"{"intent":"display"}"#)
            .unwrap_or_else(|e| panic!("{label}: op55 slice failed: {e}"));
        assert_eq!(
            Document::load_mem(&slice).unwrap().get_pages().len(),
            1,
            "{label}: slice"
        );
        load_viewer_page_source(pdf, len, 1)
            .unwrap_or_else(|e| panic!("{label}: op52 Paint read failed: {e}"));
    }

    fn assert_non_viewer_paths_reject(pdf: &[u8], label: &str) {
        let len = pdf.len() as u64;
        assert!(SourcePdf::open(pdf, len).is_err(), "{label}: open");
        assert!(
            SourcePdf::open_plaintext(pdf, len).is_err(),
            "{label}: open_plaintext"
        );
        assert!(
            SourcePdf::open_append_base(pdf, len).is_err(),
            "{label}: open_append_base"
        );
        assert!(
            SourcePdf::open_strict_verify(pdf, len).is_err(),
            "{label}: open_strict_verify"
        );
        assert!(
            SourcePdf::open_conformance(pdf, len).is_err(),
            "{label}: open_conformance"
        );
        assert!(
            ScanCleanupSourceSession::open(pdf, len)
                .and_then(|mut s| s.ensure_pages_loaded(&[1]).map(|_| ()))
                .is_err(),
            "{label}: ScanCleanupSourceSession"
        );
    }

    #[test]
    fn viewer_only_recovers_classic_xref_pointers_one_byte_late() {
        let mut pdf = build_xref_compat_pdf(&[], "1 0 R", false, None);
        let xref = find_subslice(&pdf, b"\nxref\n").unwrap() + 1;
        let digits = find_subslice(&pdf, b"startxref\n").unwrap() + b"startxref\n".len();
        pdf.truncate(digits);
        let shifted = |shift: usize, before: u8| {
            let mut bytes = pdf.clone();
            bytes[xref - 1] = before;
            bytes.extend_from_slice(format!("{}\n%%EOF\n", xref + shift).as_bytes());
            bytes
        };
        let valid = shifted(1, b'\n');
        assert_viewer_reads_hello(&valid, "terminal xref one byte late");
        assert_non_viewer_paths_reject(&valid, "terminal xref one byte late");
        // An incremental revision may repeat the same misplaced pointer in /Prev.
        let mut updated = valid.clone();
        let newest = updated.len();
        updated.extend_from_slice(format!(
            "xref\n0 1\n0000000000 65535 f \ntrailer\n<< /Size 6 /Root 1 0 R /Prev {} >>\nstartxref\n{}\n%%EOF\n",
            xref + 1, newest + 1
        ).as_bytes());
        assert_viewer_reads_hello(&updated, "both classic tables one byte late");
        assert_non_viewer_paths_reject(&updated, "both classic tables one byte late");
        // A missing byte before the first object shifts every in-use entry too.
        let shift_entries = |mut bytes: Vec<u8>| {
            let first = find_subslice(&bytes, b"0000000000 65535 f \n").unwrap() + 20;
            for row in bytes[first..first + 5 * 20].chunks_exact_mut(20) {
                let offset = std::str::from_utf8(&row[..10])
                    .unwrap()
                    .parse::<u64>()
                    .unwrap();
                row[..10].copy_from_slice(format!("{:010}", offset + 1).as_bytes());
            }
            bytes
        };
        let displaced = shift_entries(updated);
        assert_viewer_reads_hello(&displaced, "both tables and objects one byte late");
        assert_non_viewer_paths_reject(&displaced, "both tables and objects one byte late");
        // Older tables can have both exact and late object entries even
        // when the pointer to the table itself is correct.
        let mut mixed = shift_entries(shifted(0, b'\n'));
        let second = find_subslice(&mixed, b"0000000000 65535 f \n").unwrap() + 40;
        mixed[second..second + 10].copy_from_slice(&valid[second..second + 10]);
        assert_viewer_reads_hello(&mixed, "mixed aligned and displaced objects");
        assert_non_viewer_paths_reject(&mixed, "mixed aligned and displaced objects");
        let mut wrong_generation = displaced.clone();
        let header = find_subslice(&wrong_generation, b"1 0 obj").unwrap();
        wrong_generation[header + 2] = b'1';
        let mut wrong_number = displaced;
        wrong_number[header] = b'2';
        for bad in [
            shifted(2, b'\n'),
            shifted(1, b'%'),
            build_xref_compat_pdf(
                &[(
                    1,
                    0,
                    Some(10),
                    "11 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj",
                )],
                "1 0 R",
                false,
                None,
            ),
            wrong_generation,
            wrong_number,
        ] {
            let len = bad.len() as u64;
            assert!(read_viewer_data(bad.as_slice(), len, br#"{"kind":"document"}"#).is_err());
            assert!(read_viewer_slice(bad.as_slice(), len, 1, br#"{"intent":"display"}"#).is_err());
        }
    }

    #[test]
    fn op54_op55_viewer_xref_tolerance_accepts_bounded_cases_and_preserves_strict_paths() {
        let pad = " ".repeat(4093);
        let boundary_glued = format!("{pad}6 0 obj35\nendobj");
        let boundary_empty = format!("{pad}7 0 obj\nendobj");

        // Incremental update: rev 2 zeroes obj 6, shadowing rev 1's [0 0 50 50] CropBox.
        let mut shadowed = build_xref_compat_pdf(
            &[
                (3, 0, None, "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /CropBox 6 0 R /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj"),
                (6, 0, None, "6 0 obj\n[0 0 50 50]\nendobj"),
            ],
            "1 0 R",
            false,
            None,
        );
        let prev_xref = find_subslice(&shadowed, b"\nxref\n").unwrap() + 1;
        let rev2_xref = shadowed.len();
        shadowed.extend_from_slice(
            format!("xref\n6 1\n0000000000 00000 n \ntrailer\n<< /Size 7 /Root 1 0 R /Prev {prev_xref} >>\nstartxref\n{rev2_xref}\n%%EOF\n").as_bytes(),
        );

        let mut wide_free = shadowed.clone();
        let row = find_subslice(&wide_free[rev2_xref..], b"00000 n ").unwrap() + rev2_xref;
        wide_free[row..row + 5].copy_from_slice(b"99999");

        let tolerant_cases: Vec<(&str, Vec<u8>)> = vec![
            ("zero-offset-ignores-unused-generation", wide_free),
            (
                "plus-header-and-xref-stream",
                build_xref_compat_pdf(
                    &[
                        (2, 0, None, "2 0 obj\n<< /Type /Pages /Kids [3 1 R] /Count 1 >>\nendobj"),
                        (3, 1, None, "+3 +1 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj"),
                    ],
                    "1 0 R",
                    true,
                    Some("+6 +0 obj"),
                ),
            ),
            (
                "empty-indirect-object",
                build_xref_compat_pdf(
                    &[
                        (3, 0, None, "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /CropBox 6 0 R /Annots 7 0 R /Resources << /Font << /F1 4 0 R >> /ExtGState 6 0 R >> /Contents 5 0 R >>\nendobj"),
                        (6, 0, None, "6 0 obj\nendobj"),
                        (7, 0, None, "7 0 obj % empty\n endobj"),
                    ],
                    "1 0 R",
                    false,
                    None,
                ),
            ),
            (
                "glued-obj-integer",
                build_xref_compat_pdf(
                    &[
                        (3, 0, None, "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Rotate 7 0 R /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj"),
                        (5, 0, None, "5 0 obj\n<< /Length 6 0 R >>\nstream\nBT /F1 12 Tf 10 50 Td (Hello) Tj ET\nendstream\nendobj"),
                        (6, 0, None, "6 0 obj35\nendobj"),
                        (7, 0, None, "7 0 obj+0\nendobj"),
                    ],
                    "1 0 R",
                    false,
                    None,
                ),
            ),
            (
                "zero-offset-classic-xref",
                build_xref_compat_pdf(
                    &[
                        (3, 0, None, "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /CropBox 6 0 R /Annots 6 0 R /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj"),
                        (6, 0, Some(0), "6 0 obj\n[0 0 200 100]\nendobj"),
                    ],
                    "1 0 R",
                    false,
                    None,
                ),
            ),
            (
                "zero-offset-xref-stream",
                build_xref_compat_pdf(
                    &[
                        (3, 0, None, "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /CropBox 6 0 R /Annots 6 0 R /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj"),
                        (6, 0, Some(0), "6 0 obj\n[0 0 200 100]\nendobj"),
                    ],
                    "1 0 R",
                    true,
                    None,
                ),
            ),
            (
                "window-boundary-glued-and-empty",
                build_xref_compat_pdf(
                    &[
                        (3, 0, None, "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /CropBox 7 0 R /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj"),
                        (5, 0, None, "5 0 obj\n<< /Length 6 0 R >>\nstream\nBT /F1 12 Tf 10 50 Td (Hello) Tj ET\nendstream\nendobj"),
                        (6, 0, None, &boundary_glued),
                        (7, 0, None, &boundary_empty),
                    ],
                    "1 0 R",
                    false,
                    None,
                ),
            ),
            ("zero-offset-shadows-older-revision", shadowed),
        ];

        for (label, pdf) in &tolerant_cases {
            assert_viewer_reads_hello(pdf, label);
            assert_non_viewer_paths_reject(pdf, label);
        }

        // Baseline control: leading whitespace/comments and nonzero generations remain supported.
        let baseline = build_xref_compat_pdf(
            &[
                (1, 2, None, "   % c\r\n1 2 obj\n<< /Type /Catalog /Pages 2 3 R >>\nendobj"),
                (2, 3, None, "\t\x0c 2 3 obj\n<< /Type /Pages /Kids [3 4 R] /Count 1 >>\nendobj"),
                (3, 4, None, "   \n3 % c\n 4 obj<< /Type /Page /Parent 2 3 R /MediaBox [0 0 200 100] /Resources << /Font << /F1 4 5 R >> >> /Contents 5 6 R >>\nendobj"),
                (4, 5, None, "4 5 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj"),
                (5, 6, None, "   5 6 obj\n<< /Length 35 >>\nstream\nBT /F1 12 Tf 10 50 Td (Hello) Tj ET\nendstream\nendobj"),
            ],
            "1 2 R",
            false,
            None,
        );
        assert_viewer_reads_hello(&baseline, "leading-ws-and-nonzero-gen");
    }

    #[test]
    fn op54_op55_viewer_xref_tolerance_rejects_mismatches_malformed_glued_and_limits() {
        let classic =
            |ov: &[(u32, u16, Option<u64>, &str)]| build_xref_compat_pdf(ov, "1 0 R", false, None);
        let page_crop6 =
            "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /CropBox 6 0 R >>\nendobj";
        let page_rot6 =
            "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Rotate 6 0 R >>\nendobj";
        let page_min = "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] >>";
        let page_header =
            |hdr: &str| classic(&[(3, 0, None, &format!("{hdr}\n{page_min}\nendobj"))]);

        let mut wide_live = classic(&[]);
        let row = find_subslice(&wide_live, b"00000 n ").unwrap();
        wide_live[row..row + 5].copy_from_slice(b"99999");

        let must_fail: Vec<(&str, Vec<u8>)> = vec![
            ("nonzero-offset-invalid-generation", wide_live),
            ("obj-num-mismatch-plus", page_header("+99 0 obj")),
            (
                "obj-num-mismatch-empty",
                classic(&[(3, 0, None, page_crop6), (6, 0, None, "99 0 obj\nendobj")]),
            ),
            (
                "obj-num-mismatch-glued",
                classic(&[(3, 0, None, page_rot6), (6, 0, None, "99 0 obj0\nendobj")]),
            ),
            ("gen-mismatch-plus", page_header("3 +1 obj")),
            (
                "glued-obj-null",
                classic(&[
                    (3, 0, None, page_crop6),
                    (6, 0, None, "6 0 objnull\nendobj"),
                ]),
            ),
            (
                "glued-obj-trailing-junk",
                classic(&[
                    (3, 0, None, page_rot6),
                    (6, 0, None, "6 0 obj0junk\nendobj"),
                ]),
            ),
            (
                "glued-obj-trailing-delimiter",
                classic(&[
                    (3, 0, None, page_rot6),
                    (6, 0, None, "6 0 obj0/Foo\nendobj"),
                ]),
            ),
            (
                "glued-obj-trailing-ref",
                classic(&[
                    (3, 0, None, page_rot6),
                    (6, 0, None, "6 0 obj0 0 R\nendobj"),
                ]),
            ),
            (
                "glued-obj-missing-endobj",
                classic(&[(3, 0, None, page_rot6), (6, 0, None, "6 0 obj0")]),
            ),
            ("double-plus-header", page_header("++3 0 obj")),
            ("glued-gen-obj", page_header("3 0obj")),
            ("non-ws-displaced-offset", page_header("xyz 3 0 obj")),
            (
                "empty-obj-required-page",
                classic(&[(3, 0, None, "3 0 obj\nendobj")]),
            ),
            (
                "zero-offset-required-root",
                classic(&[(
                    1,
                    0,
                    Some(0),
                    "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj",
                )]),
            ),
            (
                "zero-offset-required-page",
                classic(&[(3, 0, Some(0), &format!("3 0 obj\n{page_min}\nendobj"))]),
            ),
            (
                "fixture-generation-collision",
                include_bytes!("../../tests/fixtures/page-engine/generation-collision.pdf")
                    .to_vec(),
            ),
            (
                "fixture-width-1-9-2-ceiling",
                include_bytes!("../../tests/fixtures/ws08c/width-1-9-2.pdf").to_vec(),
            ),
        ];

        for (label, pdf) in &must_fail {
            let len = pdf.len() as u64;
            assert!(
                read_viewer_data(pdf.as_slice(), len, br#"{"kind":"page","pageNumber":1}"#)
                    .is_err(),
                "{label}: op54 page must fail closed"
            );
            assert!(
                read_viewer_slice(pdf.as_slice(), len, 1, br#"{"intent":"display"}"#).is_err(),
                "{label}: op55 slice must fail closed"
            );
        }
    }
}
