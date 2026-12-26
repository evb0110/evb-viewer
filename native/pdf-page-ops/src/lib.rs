#[cfg(test)]
mod mrc_geometry_tests;
mod page_sizes;
mod scan_cleanup_pdf;
mod viewer_paths;
mod viewer_resources;
pub(crate) use evb_pdf_reader::viewer_text;

use evb_native_support::{bounded_io::deserialize_bounded_vec, NativeError, NativeErrorCode};
use lopdf::dictionary;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, StringFormat};
pub(crate) use page_sizes::read_page_geometry_table;
pub(crate) use page_sizes::write_page_sizes_sidecar_to_sink;
use scan_cleanup_pdf::{
    extract_mrc_decoded_session, extract_mrc_layer_from_source,
    inspect_scan_cleanup_pdf_range_session, inspect_scan_cleanup_pdf_source,
    render_scan_cleanup_raster_session, ExtractMrcDecodedOutcome, ExtractMrcLayerOutcome,
    RenderScanCleanupRasterFileReport,
};
#[cfg(test)]
use serde::de::DeserializeOwned;
use serde::Deserialize;
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BinaryHeap, HashMap, HashSet},
    error::Error,
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

mod annotation_identity;
mod annotation_index;
mod annotation_parse;
mod annotation_recovery;
mod annotation_streams;
mod annotation_threads;
mod annotations;
mod catalog;
mod conformance;
pub(crate) use evb_pdf_reader::content_parse;
mod decrypt;
mod equalize_sizes;
mod file_request;
mod job_source;
pub use job_source::{job_source, scratch_source};
mod incremental;
mod incremental_document;
mod input;
mod inspect_optimize;
mod internal_destinations;
pub(crate) use evb_pdf_reader::load_policy;
mod lossless_images;
mod markup;
mod markup_geometry;
mod markup_hints;
mod note_markers;
mod note_placement;
pub mod ocr_job;
mod ocr_layer;
mod ocr_layer_contents;
#[cfg(any(not(target_family = "wasm"), feature = "optimization"))]
pub mod optimization;
mod outline;
mod overlay_destinations;
mod overlay_sources;
mod page_geometry;
pub(crate) use evb_pdf_reader::page_locator;
mod page_structure_edit;
mod page_tree_ops;
mod page_tree_repair;
mod pdf_source;
mod pdf_writer;
mod placed_image_raster;
mod placed_images;
mod placement;
mod postconditions;
mod print_layout;
mod recompress_images;
mod replace_page_images;
mod resource_pruning;
mod rich_text;
mod shape_index;
mod shapes;
mod split_catalog;
mod split_navigation;
mod split_output;
mod split_pages;
pub mod structure;
mod synthesized_appearance;
mod terminal_xref;
mod text_box_appearance;
mod text_box_font;
mod text_layer;
mod types;

#[cfg(test)]
fn read_json_sidecar<T: DeserializeOwned>(path: &std::path::Path, label: &str) -> Result<T> {
    deserialize_json_file_bounded(path, MAX_SIDECAR_BYTES, label).map_err(|error| {
        if error.code == NativeErrorCode::Io {
            domain_error(NativeErrorCode::InvalidRequest, error.message)
        } else {
            Box::new(error)
        }
    })
}

pub(crate) use annotation_identity::*;
pub(crate) use annotation_index::*;
pub(crate) use annotation_parse::*;
pub(crate) use annotation_recovery::*;
pub(crate) use annotation_streams::*;
pub(crate) use annotations::*;
pub(crate) use catalog::*;
pub(crate) use conformance::*;
pub(crate) use content_parse::*;
pub(crate) use decrypt::*;
pub(crate) use equalize_sizes::*;
#[cfg(not(any(target_family = "wasm", target_os = "android")))]
pub use file_request::{
    prepared_tile_page_bytes, release_held_tile_pictures, release_prepared_tile_pages,
};
pub use file_request::{FileOperation, FileReport, FileRequest, FileRequestIo, FileRequestRunner};
pub(crate) use incremental::*;
pub(crate) use incremental_document::*;
pub(crate) use input::*;
pub(crate) use inspect_optimize::*;
pub(crate) use load_policy::*;
pub(crate) use markup::*;
pub(crate) use markup_geometry::*;
pub(crate) use markup_hints::*;
pub(crate) use note_markers::*;
pub(crate) use note_placement::*;
pub(crate) use ocr_layer::*;
pub(crate) use ocr_layer_contents::*;
pub(crate) use outline::*;
pub(crate) use overlay_sources::*;
pub(crate) use page_geometry::*;
pub(crate) use page_locator::*;
pub(crate) use page_structure_edit::*;
pub(crate) use page_tree_ops::*;
pub(crate) use page_tree_repair::*;
pub use pdf_source::viewer::{
    appearances::page_slice,
    dpi::{
        page_export_pictures, page_image_dpi, page_picture_bytes, ClippedPageCoverage,
        ExportPageCoverage, ExportPageDpi, PageImageDpi,
    },
    evb_read_viewer_data, evb_read_viewer_slice_with_prefix,
};
pub(crate) use pdf_source::*;
pub(crate) use pdf_writer::*;
pub(crate) use placed_image_raster::*;
pub(crate) use placed_images::*;
pub(crate) use placement::*;
pub(crate) use postconditions::*;
pub(crate) use print_layout::*;
pub(crate) use recompress_images::*;
pub(crate) use replace_page_images::*;
pub(crate) use shape_index::*;
pub(crate) use shapes::*;
pub(crate) use split_catalog::*;
pub(crate) use split_navigation::*;
pub(crate) use split_pages::*;
pub(crate) use synthesized_appearance::*;
pub(crate) use terminal_xref::*;
pub(crate) use text_box_appearance::*;
pub(crate) use text_layer::*;
pub(crate) use types::*;

pub use incremental::{fuzz_parse_incremental_xref_stream, fuzz_parse_incremental_xref_table};
pub use ocr_layer::drawn;
pub use page_structure_edit::{merge_sources, DisabledAction, FormAction, Merged};
pub use types::Result;

#[cfg(test)]
extern crate self as evb_pdf_page_ops;
#[cfg(test)]
#[path = "../tests/support/requests.rs"]
mod test_requests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::page_geometry::write_page_geometry;
    use crate::FileOperation as Op;
    use lopdf::{dictionary, Object};
    use std::{
        fs::{read, remove_file, write},
        time::{SystemTime, UNIX_EPOCH},
    };

    include!("tests/support.rs");
    include!("tests/decryption.rs");
    include!("tests/crop.rs");
    include!("tests/equalize_sizes.rs");
    include!("tests/notes.rs");
    include!("tests/request_admission.rs");
    include!("tests/identity_bindings.rs");
    include!("tests/placed_images.rs");
    include!("tests/placed_image_raster.rs");
    include!("tests/annotation_recovery.rs");
    include!("tests/markup_shapes.rs");
    include!("tests/rotation.rs");
    include!("tests/catalog.rs");
    include!("tests/page_tree_ops.rs");
    include!("tests/imported_structure.rs");
    include!("tests/resource_pruning.rs");
}

#[cfg(test)]
#[path = "tests/file_requests.rs"]
mod file_request_tests;

#[cfg(test)]
#[path = "tests/writer_parity.rs"]
mod writer_parity;

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
#[link(wasm_import_module = "evb_host")]
extern "C" {
    fn evb_host_random_fill(pointer: *mut u8, len: usize) -> i32;
}

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
#[no_mangle]
unsafe extern "Rust" fn __getrandom_v03_custom(
    dest: *mut u8,
    len: usize,
) -> std::result::Result<(), getrandom::Error> {
    if len == 0 {
        return Ok(());
    }
    if dest.is_null() {
        return Err(getrandom::Error::new_custom(1));
    }
    if evb_host_random_fill(dest, len) == 0 {
        Ok(())
    } else {
        Err(getrandom::Error::new_custom(2))
    }
}

#[cfg(test)]
use evb_native_support::bounded_io::{deserialize_json_file_bounded, read_file_bounded};
#[cfg(test)]
use std::{fs::OpenOptions, io::BufReader};

#[cfg(test)]
pub(crate) fn load_pdf_path(path: &Path) -> Result<Document> {
    let bytes = read_file_bounded(
        path,
        load_policy::PDF_PATH_LOAD_POLICY.max_encoded_bytes,
        "PDF input",
    )
    .map_err(|error| Box::new(error) as Box<dyn Error>)?;
    load_policy::load_pdf_bytes_with_policy_and_password(
        &bytes,
        load_policy::PDF_PATH_LOAD_POLICY,
        None,
    )
}

#[cfg(test)]
pub(crate) fn load_print_layout_pdf_path(path: &Path) -> Result<Document> {
    let bytes = read_file_bounded(
        path,
        load_policy::PRINT_LAYOUT_LOAD_POLICY.max_encoded_bytes,
        "PDF input",
    )
    .map_err(|error| Box::new(error) as Box<dyn Error>)?;
    load_policy::load_pdf_bytes_with_policy(&bytes, load_policy::PRINT_LAYOUT_LOAD_POLICY)
}
pub use scan_cleanup_pdf::{
    plan_exact_scan, read_exact_scan, stream_exact_scan, ExactScanPlan, ExactScanRaster,
    ExactScanRows, ScanExport, ScanGrid, ScanSource,
};
