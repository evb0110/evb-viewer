use evb_pdf_image_combine::{write_pdf, InputSource, PageSpec, PdfBuildOptions, PdfPageSize};

use std::{
    fs::{self, File},
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

const FIXTURES: [&str; 4] = [
    "scan-page-000-body.pbm",
    "scan-page-002-body.pbm",
    "scan-page-007-notes.pbm",
    "scan-page-000-body-509.pbm",
];

#[test]
fn concurrent_page_encoding_produces_the_same_bytes_and_page_order_as_one_thread() {
    let single = combine(1);
    let concurrent = combine(8);

    assert!(
        single.pdf == concurrent.pdf,
        "combined bytes must not depend on the encoder fan-out: {} vs {} bytes",
        single.pdf.len(),
        concurrent.pdf.len()
    );
    assert_eq!(single.progress, (1..=12).collect::<Vec<_>>());
    assert_eq!(concurrent.progress, (1..=12).collect::<Vec<_>>());

    // Page N must carry fixture N of the repeating manifest cycle: the 509-wide
    // fixture pins the position of every fourth page against reordering.
    let widths = image_widths(&concurrent.pdf);
    assert_eq!(widths.len(), 12);
    for (index, width) in widths.into_iter().enumerate() {
        let expected = if index % FIXTURES.len() == 3 {
            509
        } else {
            512
        };
        assert_eq!(
            width,
            expected,
            "page {} is out of manifest order",
            index + 1
        );
    }
}

#[test]
fn a_failing_page_fails_the_whole_combine_under_fan_out() {
    let scratch = Scratch::new("fan-out-failure");
    let truncated = scratch.path("truncated.pbm");
    fs::write(&truncated, b"P4\n512 512\n").unwrap();
    let result = write_pdf(
        Vec::new(),
        fixture_pages(3).chain([mask_page(truncated)]),
        &PdfBuildOptions {
            worker_threads: 8,
            ..PdfBuildOptions::default()
        },
        |_| {},
    );

    assert!(result.is_err());
}

struct Combined {
    pdf: Vec<u8>,
    progress: Vec<usize>,
}

fn combine(threads: usize) -> Combined {
    let mut progress = Vec::new();
    let pdf = write_pdf(
        Vec::new(),
        fixture_pages(12),
        &PdfBuildOptions {
            worker_threads: threads,
            ..PdfBuildOptions::default()
        },
        |processed| progress.push(processed),
    )
    .unwrap();
    Combined { pdf, progress }
}

fn fixture_pages(count: usize) -> impl Iterator<Item = PageSpec<InputSource<'static>>> {
    let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../jbig2-codec/tests/fixtures");
    (0..count).map(move |page| mask_page(fixtures.join(FIXTURES[page % FIXTURES.len()])))
}

fn mask_page(path: PathBuf) -> PageSpec<InputSource<'static>> {
    PageSpec::Mask {
        page_size: PdfPageSize {
            width_points: 144.0,
            height_points: 144.0,
        },
        foreground_mask: InputSource::File {
            file: File::open(&path).unwrap(),
            label: path,
        },
    }
}

fn image_widths(pdf: &[u8]) -> Vec<u32> {
    String::from_utf8_lossy(pdf)
        .match_indices("/Subtype /Image /Width ")
        .map(|(index, marker)| {
            String::from_utf8_lossy(pdf)[index + marker.len()..]
                .split_whitespace()
                .next()
                .unwrap()
                .parse()
                .unwrap()
        })
        .collect()
}

struct Scratch {
    dir: PathBuf,
}

impl Scratch {
    fn new(test: &str) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "evb-pdf-image-combine-{test}-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        Self { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}
