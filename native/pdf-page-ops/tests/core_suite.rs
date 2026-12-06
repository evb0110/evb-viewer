#[path = "support/requests.rs"]
mod requests;

#[path = "../../test-support/external_tool.rs"]
mod external_tool;
#[path = "../../test-support/sparse_file.rs"]
mod sparse_file;

#[path = "core_suite/annotation_parse.rs"]
mod annotation_parse;

#[path = "core_suite/annotation_round_trip.rs"]
mod annotation_round_trip;

#[path = "core_suite/damaged_recovery.rs"]
mod damaged_recovery;

#[path = "core_suite/decrypt_requests.rs"]
mod decrypt_requests;

#[path = "core_suite/error_classification.rs"]
mod error_classification;

#[path = "core_suite/provenance.rs"]
mod provenance;

#[path = "core_suite/recompress_images.rs"]
mod recompress_images;

#[path = "core_suite/replace_page_images.rs"]
mod replace_page_images;

#[path = "core_suite/split_pages.rs"]
mod split_pages;

#[path = "core_suite/text_layer.rs"]
mod text_layer;
