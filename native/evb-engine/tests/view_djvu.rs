//! The DjVu session of `evb-engine view` against the M06 controls of
//! docs/gpui-migration.md: composed tiles equal the `djvu-read` full-page
//! oracle, concurrent tiles of one page share one conversion, refused
//! components leave the session usable, and text zones and component
//! bookmarks resolve to their pages.
#![cfg(not(any(target_family = "wasm", target_os = "android")))]

use evb_engine::view::serve;
use serde_json::{json, Value};
#[cfg(unix)]
use std::process::{Command, Stdio};
use std::{
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    thread,
};

struct Reply {
    header: Value,
    payload: Vec<u8>,
}

/// Runs one view session over request lines and splits its framed replies.
fn view(lines: &[Value]) -> Vec<Reply> {
    let input = lines.iter().fold(String::new(), |mut input, line| {
        input.push_str(&line.to_string());
        input.push('\n');
        input
    });
    let mut output = Vec::new();
    serve(input.as_bytes(), &mut output).unwrap();
    let mut rest = output.as_slice();
    let mut replies = Vec::new();
    while !rest.is_empty() {
        let end = rest.iter().position(|&byte| byte == b'\n').unwrap();
        let header: Value = serde_json::from_slice(&rest[..end]).unwrap();
        let bytes = header["bytes"].as_u64().unwrap() as usize;
        replies.push(Reply {
            payload: rest[end + 1..end + 1 + bytes].to_vec(),
            header,
        });
        rest = &rest[end + 1 + bytes..];
    }
    replies
}

/// A running view session that answers one request at a time, so a test can
/// change files between requests.
struct Live {
    requests: Option<Box<dyn Write>>,
    replies: Box<dyn BufRead>,
    server: Option<Box<dyn FnOnce()>>,
}

impl Live {
    fn start() -> Self {
        let (input, requests) = io::pipe().unwrap();
        let (replies, output) = io::pipe().unwrap();
        let server = thread::spawn(move || serve(BufReader::new(input), output));
        Self {
            requests: Some(Box::new(requests)),
            replies: Box::new(BufReader::new(replies)),
            server: Some(Box::new(move || server.join().unwrap().unwrap())),
        }
    }

    /// The engine as its own process, under the open-file limit of an app
    /// started from the macOS Dock.
    #[cfg(unix)]
    fn limited_to_256_files() -> Self {
        let mut child = Command::new("sh")
            .args(["-c", "ulimit -n 256 && exec \"$0\" view"])
            .arg(env!("CARGO_BIN_EXE_evb-engine"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        Self {
            requests: Some(Box::new(child.stdin.take().unwrap())),
            replies: Box::new(BufReader::new(child.stdout.take().unwrap())),
            server: Some(Box::new(move || assert!(child.wait().unwrap().success()))),
        }
    }

    fn send(&mut self, line: &Value) -> Reply {
        let requests = self.requests.as_mut().unwrap();
        writeln!(requests, "{line}").unwrap();
        requests.flush().unwrap();
        self.reply()
    }

    fn reply(&mut self) -> Reply {
        let mut header = Vec::new();
        self.replies.read_until(b'\n', &mut header).unwrap();
        let header: Value = serde_json::from_slice(&header).unwrap();
        let mut payload = vec![0; header["bytes"].as_u64().unwrap() as usize];
        self.replies.read_exact(&mut payload).unwrap();
        Reply { header, payload }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        drop(self.requests.take());
        if let Some(server) = self.server.take() {
            server();
        }
    }
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures")
}

fn source(name: &str) -> PathBuf {
    fixtures().join("djvu/sources").join(name)
}

fn eusebius() -> PathBuf {
    fixtures().join("electron/djvu-fixtures/eusebius-syriac-1898-80-pages.djvu")
}

fn open(path: &Path, components: &[(&str, &Path)]) -> Value {
    let components: Vec<Value> = components
        .iter()
        .map(|(name, path)| json!({"name": name, "path": path}))
        .collect();
    json!({"open": {"path": path, "revision": "r1", "components": components}})
}

fn tile(generation: u64, page: u32, size: (u32, u32), rotation: u16, rect: [u32; 4]) -> Value {
    json!({"djvuRender": {
        "generation": generation, "page": page, "width": size.0, "height": size.1,
        "rotation": rotation, "rect": rect, "maxBytes": rect[2] * rect[3] * 4,
    }})
}

fn read(generation: u64, task: Value) -> Value {
    json!({"djvuRead": {"generation": generation, "task": task}})
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("evb-view-djvu-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    /// A disposable copy of the indirect book and its two siblings.
    fn indirect(&self) -> (PathBuf, PathBuf, PathBuf) {
        let copy = |name: &str| {
            let path = self.0.join(name);
            fs::copy(source("indirect").join(name), &path).unwrap();
            path
        };
        (
            copy("index.djvu"),
            copy("low-dpi.djvu"),
            copy("high-dpi.djvu"),
        )
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The `evb-djvu` full page at a target size, as upright RGB.
fn oracle(inputs: &[&Path], components: &[&str], page: u32, size: (u32, u32)) -> Vec<u8> {
    let bytes = fs::read(inputs[0]).unwrap();
    let mut doc = evb_djvu::Document::open(&bytes).unwrap();
    let djvu_page = doc
        .page(page as usize, |id| {
            let index = components
                .iter()
                .position(|name| *name == id)
                .ok_or_else(|| evb_djvu::Error::Missing(id.to_owned()))?;
            fs::read(inputs[index + 1]).map_err(evb_djvu::Error::Io)
        })
        .unwrap();
    match evb_djvu::render(
        djvu_page,
        &evb_djvu::RenderOptions {
            mode: evb_djvu::Mode::Color,
            pixel_format: evb_djvu::PixelFormat::Rgb,
            target_width: Some(size.0 as usize),
            target_height: Some(size.1 as usize),
            rect: None,
        },
    )
    .unwrap()
    {
        Some(raster) => {
            assert_eq!(
                (raster.width, raster.height),
                (size.0 as usize, size.1 as usize)
            );
            raster.bytes
        }
        None => vec![255; size.0 as usize * size.1 as usize * 3],
    }
}

/// Rotates upright RGB clockwise into display RGBA.
fn display(rgb: &[u8], (w, h): (usize, usize), rotation: u16) -> Vec<u8> {
    let dw = if rotation.is_multiple_of(180) { w } else { h };
    let mut out = vec![0; w * h * 4];
    for uy in 0..h {
        for ux in 0..w {
            let (dx, dy) = match rotation {
                90 => (h - 1 - uy, ux),
                180 => (w - 1 - ux, h - 1 - uy),
                270 => (uy, w - 1 - ux),
                _ => (ux, uy),
            };
            let at = (dy * dw + dx) * 4;
            out[at..at + 3].copy_from_slice(&rgb[(uy * w + ux) * 3..][..3]);
            out[at + 3] = 255;
        }
    }
    out
}

/// Opens `path`, composes `page` at `size` from uneven tiles for each
/// rotation and compares the result with the rotated oracle.
fn composes(path: &Path, components: &[(&str, &Path)], page: u32, size: (u32, u32)) {
    let inputs: Vec<&Path> = std::iter::once(path)
        .chain(components.iter().map(|(_, path)| *path))
        .collect();
    let names: Vec<&str> = components.iter().map(|(name, _)| *name).collect();
    let upright = oracle(&inputs, &names, page, size);
    // With few threads the session converts the page once and cuts the tiles
    // from it. With more it can compose each tile from the page's layers.
    for (threads, rotation) in [1, 4]
        .into_iter()
        .flat_map(|threads| [0u16, 90, 180, 270].map(|rotation| (threads, rotation)))
    {
        let (dw, dh) = if rotation.is_multiple_of(180) {
            size
        } else {
            (size.1, size.0)
        };
        let (split_x, split_y) = (dw / 3 + 1, dh * 2 / 3);
        let rects = [
            [0, 0, split_x, split_y],
            [split_x, 0, dw - split_x, split_y],
            [0, split_y, split_x, dh - split_y],
            [split_x, split_y, dw - split_x, dh - split_y],
        ];
        let mut lines = vec![open(path, components)];
        lines.extend(
            rects
                .iter()
                .enumerate()
                .map(|(index, rect)| tile(index as u64, page, (dw, dh), rotation, *rect)),
        );
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap();
        let replies = pool.install(|| view(&lines));
        let mut composed = vec![0; dw as usize * dh as usize * 4];
        for (reply, rect) in replies[1..].iter().zip(rects) {
            let header = &reply.header;
            assert_eq!(header["type"], "djvu-tile", "{header}");
            assert_eq!(header["format"], "rgba8");
            assert_eq!(header["stride"], rect[2] * 4);
            assert_eq!(header["present"], true);
            assert_eq!(reply.payload.len(), (rect[2] * rect[3] * 4) as usize);
            let stride = rect[2] as usize * 4;
            for row in 0..rect[3] as usize {
                let at = ((rect[1] as usize + row) * dw as usize + rect[0] as usize) * 4;
                composed[at..at + stride].copy_from_slice(&reply.payload[row * stride..][..stride]);
            }
        }
        let expected = display(&upright, (size.0 as usize, size.1 as usize), rotation);
        assert!(
            composed == expected,
            "{} page {page} rotation {rotation} threads {threads}",
            path.display()
        );
        // All four tiles come from one read of the page.
        let counters = |reply: usize| &replies[reply].header["counters"];
        assert_eq!(counters(4)["componentReads"], counters(1)["componentReads"]);
        if threads == 1 {
            assert_eq!(counters(4)["decodes"], 1);
        }
    }
}

#[test]
fn a_turned_page_opens_with_the_turn_to_upright() {
    let scratch = Scratch::new("turns");
    let mut bytes = fs::read(source("search-marker.djvu")).unwrap();
    // The orientation byte of the only page's INFO chunk.
    for (flag, rotation, width) in [(1, 0, 300), (6, 90, 140), (2, 180, 300), (5, 270, 140)] {
        bytes[33] = flag;
        let book = scratch.0.join(format!("turn-{flag}.djvu"));
        fs::write(&book, &bytes).unwrap();
        let replies = view(&[open(&book, &[])]);
        let page = &replies[0].header["djvu"]["pages"][0];
        assert_eq!(page["rotation"], rotation, "{page}");
        assert_eq!(page["width"], width, "{page}");
    }
}

#[test]
fn composed_tiles_equal_the_djvu_read_oracle() {
    let book = eusebius();
    let opened = view(&[open(&book, &[])]);
    let header = &opened[0].header;
    assert_eq!(header["type"], "opened", "{header}");
    assert_eq!(header["djvu"]["pageCount"], 80);
    assert_eq!(header["djvu"]["docType"], "bundled");
    let pages = header["djvu"]["pages"].as_array().unwrap();
    assert!(pages.iter().all(|page| page["width"].as_u64() > Some(0)));
    for page in [1u32, 17, 80] {
        let size = &pages[page as usize - 1];
        let (width, height) = (
            size["width"].as_u64().unwrap(),
            size["height"].as_u64().unwrap(),
        );
        // About a screen-sized page, and above the page's native size.
        composes(&book, &[], page, ((width / 5) as u32, (height / 5) as u32));
    }
    composes(&source("layered.djvu"), &[], 1, (61, 43));
    composes(&source("color-text-stamps-maps.djvu"), &[], 1, (300, 211));
    let dir = source("indirect");
    let components = [
        ("low-dpi.djvu", dir.join("low-dpi.djvu")),
        ("high-dpi.djvu", dir.join("high-dpi.djvu")),
    ];
    let components: Vec<(&str, &Path)> = components
        .iter()
        .map(|(name, path)| (*name, path.as_path()))
        .collect();
    composes(&dir.join("index.djvu"), &components, 2, (700, 700));
}

#[test]
fn four_concurrent_rectangles_of_one_page_cost_one_conversion() {
    let book = eusebius();
    let mut lines = vec![open(&book, &[])];
    for (generation, rect) in [
        [0, 0, 256, 256],
        [256, 0, 256, 256],
        [0, 256, 256, 256],
        [256, 256, 100, 100],
    ]
    .into_iter()
    .enumerate()
    {
        lines.push(tile(generation as u64, 17, (600, 880), 0, rect));
    }
    lines.push(tile(9, 18, (600, 880), 0, [0, 0, 64, 64]));
    let replies = view(&lines);
    let counters: Vec<&Value> = replies[1..].iter().map(|r| &r.header["counters"]).collect();
    for (index, tile) in counters[..4].iter().enumerate() {
        assert_eq!(replies[index + 1].header["generation"], index as u64);
        assert_eq!(tile["epoch"], 1);
        assert_eq!(tile["decodes"], 1, "{tile}");
        assert_eq!(tile["componentReads"], counters[0]["componentReads"]);
        assert_eq!(tile["retainedBytes"], 600 * 880 * 3);
    }
    assert!(counters[0]["componentReads"].as_u64() >= Some(1));
    // The next page is a second conversion and a second component read.
    assert_eq!(counters[4]["decodes"], 2);
    assert!(counters[4]["componentReads"].as_u64() > counters[0]["componentReads"].as_u64());
    assert_eq!(counters[4]["retainedBytes"], 2 * 600 * 880 * 3);

    // Release drops every retained conversion.
    let replies = view(&[
        open(&book, &[]),
        tile(1, 1, (60, 88), 0, [0, 0, 8, 8]),
        json!("release"),
        tile(2, 1, (60, 88), 0, [0, 0, 8, 8]),
    ]);
    assert_eq!(replies[2].header["type"], "released");
    assert_eq!(replies[3].header["counters"]["decodes"], 2);
    assert_eq!(replies[3].header["counters"]["retainedBytes"], 60 * 88 * 3);
}

fn assert_error(reply: &Reply, generation: u64, needle: &str) {
    let header = &reply.header;
    assert_eq!(header["type"], "error", "{header}");
    assert_eq!(header["generation"], generation, "{header}");
    assert_eq!(header["bytes"], 0);
    assert!(
        header["message"].as_str().unwrap().contains(needle),
        "{header} lacks {needle}"
    );
}

#[cfg(unix)]
#[test]
fn a_book_with_more_page_files_than_the_process_may_open_stays_readable() {
    let scratch = Scratch::new("many");
    let index = scratch.0.join("index.djvu");
    fs::copy(source("indirect-300-pages.djvu"), &index).unwrap();
    let names: Vec<String> = (1..=300).map(|page| format!("p{page:04}.djvu")).collect();
    let paths: Vec<PathBuf> = names.iter().map(|name| scratch.0.join(name)).collect();
    for path in &paths {
        fs::copy(source("indirect/low-dpi.djvu"), path).unwrap();
    }
    let components: Vec<(&str, &Path)> = names
        .iter()
        .zip(&paths)
        .map(|(name, path)| (name.as_str(), path.as_path()))
        .collect();
    let render = |page: u32| tile(u64::from(page), page, (320, 240), 0, [0, 0, 32, 32]);
    let text = |page: u32| {
        read(
            u64::from(page),
            json!({"op": "page-text", "pageNumber": page, "includeZones": true}),
        )
    };

    let mut live = Live::limited_to_256_files();
    let opened = live.send(&open(&index, &components));
    let pages = opened.header["djvu"]["pages"].as_array().unwrap();
    assert_eq!(pages.len(), 300);
    assert!(pages.iter().all(|page| page["width"] == 640), "{pages:?}");
    assert_tile(&live.send(&render(299)), 299);
    for page in 1..=300 {
        let reply = live.send(&text(page));
        assert_eq!(reply.header["type"], "data", "{}", reply.header);
    }

    // Deleted, rewritten, and swapped for a file of the same length and time.
    fs::remove_file(&paths[9]).unwrap();
    fs::write(&paths[19], b"other").unwrap();
    let swap = scratch.0.join("swap");
    fs::copy(&paths[29], &swap).unwrap();
    let modified = fs::metadata(&paths[29]).unwrap().modified().unwrap();
    let times = fs::File::options().write(true).open(&swap).unwrap();
    times.set_modified(modified).unwrap();
    fs::rename(&swap, &paths[29]).unwrap();
    for page in [10, 20, 30] {
        assert_error(
            &live.send(&render(page)),
            u64::from(page),
            &format!("p{page:04}.djvu changed after the document was opened"),
        );
        assert_tile(&live.send(&render(page + 1)), u64::from(page + 1));
    }
}

fn assert_tile(reply: &Reply, generation: u64) {
    assert_eq!(reply.header["type"], "djvu-tile", "{}", reply.header);
    assert_eq!(reply.header["generation"], generation);
    assert_eq!(reply.payload.len(), 32 * 32 * 4);
}

#[test]
fn a_non_djvu_download_names_its_format_without_replacing_the_open_document() {
    let scratch = Scratch::new("format");
    let path = scratch.0.join("download.DjV");
    let mut session = Live::start();
    let (index, low, high) = scratch.indirect();
    let book = open(&index, &[("low-dpi.djvu", &low), ("high-dpi.djvu", &high)]);
    assert_eq!(session.send(&book).header["type"], "opened");
    for (bytes, code) in [
        (b"<html><head>download failed".as_slice(), "not-djvu-html"),
        (b"  <!DOCTYPE html>\n<body>", "not-djvu-html"),
        (b"\n%PDF-1.7\n", "not-djvu-pdf"),
        (b"PK\x03\x04", "not-djvu-zip"),
        (b"PK\x05\x06", "not-djvu-zip"),
        (b"", "not-djvu-empty"),
        (b"unknown download", "not-djvu"),
        (b"FORM", "invalid-djvu"),
    ] {
        fs::write(&path, bytes).unwrap();
        let reply = session.send(&open(&path, &[]));
        assert_eq!(reply.header["code"], code, "{}", reply.header);
        assert_eq!(reply.header["type"], "error");
        assert_eq!(reply.header["bytes"], 0);
    }
    let page = session.send(&tile(1, 1, (320, 240), 0, [0, 0, 32, 32]));
    assert_tile(&page, 1);
    assert_eq!(page.header["counters"]["epoch"], 1);
    let pdf = scratch.0.join("download.pdf");
    fs::write(&pdf, b"%PDF-1.4\n").unwrap();
    assert_eq!(session.send(&open(&pdf, &[])).header["type"], "opened");
}

#[test]
fn refused_components_leave_the_session_usable() {
    let scratch = Scratch::new("components");
    let (index, low, high) = scratch.indirect();
    let page_one = |generation| tile(generation, 1, (320, 240), 0, [0, 0, 32, 32]);
    let page_two = |generation| tile(generation, 2, (256, 256), 0, [0, 0, 32, 32]);
    let text = read(
        7,
        json!({"op": "page-text", "pageNumber": 1, "includeZones": true}),
    );

    // An unauthorized sibling, and one whose name differs only in case.
    for grants in [
        vec![("low-dpi.djvu", low.as_path())],
        vec![
            ("low-dpi.djvu", low.as_path()),
            ("HIGH-DPI.djvu", high.as_path()),
        ],
    ] {
        let replies = view(&[
            open(&index, &grants),
            page_one(1),
            page_two(2),
            page_one(3),
            text.clone(),
        ]);
        assert_eq!(replies[0].header["djvu"]["pages"][1], Value::Null);
        assert_eq!(replies[0].header["djvu"]["pages"][0]["width"], 640);
        assert_tile(&replies[1], 1);
        assert_error(&replies[2], 2, "Missing DjVu component: high-dpi.djvu");
        assert_tile(&replies[3], 3);
        assert_eq!(replies[4].header["type"], "data", "{}", replies[4].header);
    }

    let both = [
        ("low-dpi.djvu", low.as_path()),
        ("high-dpi.djvu", high.as_path()),
    ];
    // A granted sibling replaced after open, then removed.
    let mut live = Live::start();
    assert_eq!(live.send(&open(&index, &both)).header["type"], "opened");
    assert_tile(&live.send(&page_one(1)), 1);
    fs::write(&high, fs::read(&low).unwrap()).unwrap();
    assert_error(
        &live.send(&page_two(2)),
        2,
        "changed after the document was opened",
    );
    assert_tile(&live.send(&page_one(3)), 3);
    fs::remove_file(&high).unwrap();
    assert_error(
        &live.send(&page_two(4)),
        4,
        "changed after the document was opened",
    );
    assert_tile(&live.send(&page_one(5)), 5);
    drop(live);

    // A granted sibling that is missing at open.
    let replies = view(&[open(&index, &both), page_two(1), page_one(2)]);
    assert_eq!(replies[0].header["djvu"]["pages"][1], Value::Null);
    assert_error(
        &replies[1],
        1,
        "The DjVu component high-dpi.djvu is missing",
    );
    assert_tile(&replies[2], 2);

    // A component granted twice refuses the open.
    let twice = [
        ("low-dpi.djvu", low.as_path()),
        ("low-dpi.djvu", low.as_path()),
    ];
    let replies = view(&[open(&index, &twice)]);
    assert_error_untagged(&replies[0], "granted twice");

    // The document itself changing is a stale revision, like a PDF.
    let book = scratch.0.join("searchable.djvu");
    fs::copy(source("searchable-mixed-dpi.djvu"), &book).unwrap();
    let mut live = Live::start();
    assert_eq!(live.send(&open(&book, &[])).header["type"], "opened");
    assert_tile(&live.send(&page_one(1)), 1);
    fs::OpenOptions::new()
        .append(true)
        .open(&book)
        .unwrap()
        .write_all(b"\0")
        .unwrap();
    let reply = live.send(&page_one(2));
    assert_eq!(reply.header["code"], "stale-revision", "{}", reply.header);
}

fn assert_error_untagged(reply: &Reply, needle: &str) {
    assert_eq!(reply.header["type"], "error", "{}", reply.header);
    assert!(
        reply.header["message"].as_str().unwrap().contains(needle),
        "{}",
        reply.header
    );
}

#[test]
fn text_zones_and_component_bookmarks_resolve_to_their_pages() {
    let zones = |page| {
        read(
            page,
            json!({"op": "page-text", "pageNumber": page, "includeZones": true}),
        )
    };
    let replies = view(&[
        open(&source("searchable-mixed-dpi.djvu"), &[]),
        zones(1),
        zones(2),
    ]);
    let first = &replies[1].header["data"];
    assert_eq!(first["op"], "page-text", "{first}");
    assert_eq!(first["value"]["text"].as_str().unwrap().trim(), "djvuwin");
    let words: Vec<&Value> = first["value"]["zones"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|zone| zone["type"] == "word")
        .collect();
    assert_eq!(words.len(), 1, "{first}");
    assert_eq!(words[0]["text"], "djvuwin");
    assert!(words[0]["xmax"].as_i64() > words[0]["xmin"].as_i64());
    let second = &replies[2].header["data"]["value"];
    assert_eq!(second["text"].as_str().unwrap().trim(), "");
    assert_eq!(second["zones"], json!([]));

    // The same text through the indirect book's authorized first component.
    let dir = source("indirect");
    let (low, high) = (dir.join("low-dpi.djvu"), dir.join("high-dpi.djvu"));
    let grants = [
        ("low-dpi.djvu", low.as_path()),
        ("high-dpi.djvu", high.as_path()),
    ];
    let replies = view(&[open(&dir.join("index.djvu"), &grants), zones(1), zones(2)]);
    assert_eq!(
        replies[1].header["data"]["value"]["text"]
            .as_str()
            .unwrap()
            .trim(),
        "djvuwin"
    );
    assert_eq!(replies[2].header["data"]["value"]["zones"], json!([]));

    // The second bookmark targets the second component, which is page 2.
    let book = source("bookmark-component-ids.djvu");
    let replies = view(&[
        open(&book, &[]),
        read(1, json!({"op": "outline"})),
        read(2, json!({"op": "page-info", "pageNumber": 2})),
    ]);
    let outline = &replies[1].header["data"]["value"];
    let raw = outline["raw"].as_array().unwrap();
    assert!(raw.len() >= 2, "{outline}");
    let target = raw[1]["url"].as_str().unwrap();
    assert_eq!(target, "#p0002.djvu", "{outline}");
    let page_index = outline["pageComponents"][target.trim_start_matches('#')].as_u64();
    assert_eq!(page_index, Some(1), "{outline}");
    assert_eq!(replies[2].header["data"]["op"], "page-info");
}

#[test]
fn protocol_golden_and_malformed_requests() {
    let book = source("layered.djvu");
    let replies = view(&[
        open(&book, &[]),
        tile(5, 1, (40, 30), 90, [2, 3, 4, 5]),
        json!({"djvuRender": {"generation": 6, "page": 1, "width": 40, "height": 30, "rect": [0, 0, 1, 1], "maxBytes": 4, "matrix": []}}),
        tile(7, 1, (40, 30), 45, [0, 0, 1, 1]),
        tile(8, 1, (40, 30), 0, [39, 0, 2, 1]),
        tile(9, 2, (40, 30), 0, [0, 0, 1, 1]),
        tile(11, 1, (40, 30), 0, [0, 0, 1, 1]),
    ]);
    let golden = json!({
        "type": "opened",
        "djvu": {"epoch": 1, "pageCount": 1, "docType": "single", "pages": [replies[0].header["djvu"]["pages"][0].clone()]},
        "bytes": 0,
    });
    assert_eq!(replies[0].header, golden);
    assert_eq!(
        replies[1].header,
        json!({
            "type": "djvu-tile", "generation": 5, "x": 2, "y": 3, "width": 4, "height": 5,
            "stride": 16, "format": "rgba8", "present": true,
            "counters": {"epoch": 1, "componentReads": 0, "decodes": 1, "retainedBytes": 30 * 40 * 3},
            "bytes": 80,
        })
    );
    // Unknown fields have no generation to echo because the request did not parse.
    assert_eq!(replies[2].header["type"], "error");
    assert_eq!(
        replies[2].header["code"], "invalid-request",
        "{}",
        replies[2].header
    );
    assert_error(&replies[3], 7, "rotation");
    assert_error(&replies[4], 8, "rectangle");
    assert_error(&replies[5], 9, "out of bounds");
    assert_eq!(replies[6].header["type"], "djvu-tile");

    // A tile over its byte allowance, a refused open that leaves the previous
    // document serving, and a reopen under the next epoch.
    let mut small = tile(1, 1, (40, 30), 0, [0, 0, 2, 2]);
    small["djvuRender"]["maxBytes"] = json!(15);
    let replies = view(&[
        open(&book, &[]),
        small,
        open(&source("corrupt-truncated.djvu"), &[]),
        tile(2, 1, (40, 30), 0, [0, 0, 2, 2]),
        open(&book, &[]),
        tile(3, 1, (40, 30), 0, [0, 0, 2, 2]),
    ]);
    assert_error(&replies[1], 1, "byte allowance");
    assert_error_untagged(&replies[2], "claims");
    assert_eq!(
        replies[3].header["type"], "djvu-tile",
        "{}",
        replies[3].header
    );
    assert_eq!(replies[3].header["counters"]["epoch"], 1);
    assert_eq!(replies[4].header["djvu"]["epoch"], 2);
    assert_eq!(replies[5].header["counters"]["epoch"], 2);

    // A page too large to retain at its target size is cut per rectangle,
    // and the decoder's own limits refuse it beyond that.
    let huge = source("huge-page.djvu");
    let replies = view(&[open(&huge, &[])]);
    let page = &replies[0].header["djvu"]["pages"][0];
    let (width, height) = (
        page["width"].as_u64().unwrap() as u32,
        page["height"].as_u64().unwrap() as u32,
    );
    let replies = view(&[
        open(&huge, &[]),
        tile(1, 1, (width, height), 0, [64, 64, 128, 128]),
        tile(2, 1, (width * 64, height * 64), 0, [0, 0, 8, 8]),
        tile(3, 1, (390, 312), 0, [0, 0, 8, 8]),
    ]);
    eprintln!(
        "huge {width}x{height}: {} | {}",
        replies[1].header, replies[2].header
    );
    assert_eq!(
        replies[1].header["type"], "djvu-tile",
        "{}",
        replies[1].header
    );
    assert_eq!(replies[1].header["counters"]["retainedBytes"], 0);
    assert_error(&replies[2], 2, "exceed");
    assert_eq!(
        replies[3].header["type"], "djvu-tile",
        "{}",
        replies[3].header
    );

    // A PDF session refuses DjVu requests and DjVu grants.
    let pdf = fixtures().join("electron/scans/reckendorf-1895-scan-1-page.pdf");
    let replies = view(&[
        json!({"open": {"path": pdf, "revision": "r1"}}),
        tile(1, 1, (40, 30), 0, [0, 0, 1, 1]),
        open(&pdf, &[("x.djvu", book.as_path())]),
    ]);
    assert_eq!(replies[0].header, json!({"type": "opened", "bytes": 0}));
    assert_error(&replies[1], 1, "No DjVu document is open");
    assert_error_untagged(&replies[2], "Only a DjVu document has components");
}

#[test]
fn cancel_skips_queued_djvu_renders_without_restarting_the_session() {
    let book = eusebius();
    let replies = view(&[
        open(&book, &[]),
        tile(1, 1, (200, 280), 0, [0, 0, 64, 64]),
        tile(2, 2, (200, 280), 0, [0, 0, 64, 64]),
        json!({"cancel": {"generation": 2}}),
        tile(3, 3, (200, 280), 0, [0, 0, 64, 64]),
        json!("close"),
    ]);
    assert_eq!(replies[0].header["type"], "opened");
    assert_eq!(replies[2].header["type"], "error", "{}", replies[2].header);
    assert_eq!(replies[2].header["generation"], 2);
    assert_eq!(replies[2].header["code"], "cancelled");
    assert_eq!(
        replies[3].header["type"], "djvu-tile",
        "{}",
        replies[3].header
    );
    assert_eq!(replies[3].header["generation"], 3);
    assert_eq!(replies[4].header["type"], "closed");
}

/// The only installed font is `boxes.ttf`, which the pages name. It has the character of page 1 and
/// not that of page 2. Page 3 has a Latin letter.
#[cfg(target_os = "linux")]
#[test]
fn a_page_without_its_font_comes_at_once_and_is_complete_when_the_fonts_are_listed() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let config = std::env::temp_dir().join(format!("evb-fonts-{}.conf", std::process::id()));
    let folder = format!("<fontconfig><dir>{}</dir></fontconfig>", fixtures.display());
    fs::write(&config, folder).unwrap();
    std::env::set_var("FONTCONFIG_FILE", &config);
    evb_engine::system_fonts::install(false);
    let mut live = Live::start();
    live.send(&open(&fixtures.join("no-font.pdf"), &[]));
    // Whether the page says that it waits for the fonts, and whether it has ink.
    let draw = |live: &mut Live, page: u32| {
        let reply = live.send(&json!({"render": {
            "generation": 1, "page": page, "matrix": [1, 0, 0, -1, 0, 200], "width": 200,
            "height": 200, "opaque": true, "slice": {"intent": "display"},
        }}));
        let ink = reply.payload.chunks_exact(4).any(|pixel| pixel[0] < 128);
        (reply.header["awaitsFonts"].as_bool().unwrap(), ink)
    };
    // A page that lacks nothing starts no list, whose message would come before the next tile.
    assert_eq!(draw(&mut live, 3), (false, true));
    assert_eq!(draw(&mut live, 1), (true, false));
    assert_eq!(live.reply().header["type"], "fonts-ready");
    assert_eq!(draw(&mut live, 1), (false, true));
    // No font has this one, so the page does not wait again.
    assert_eq!(draw(&mut live, 2), (false, false));
    fs::remove_file(config).unwrap();
}

#[test]
fn an_idle_djvu_reader_releases_its_converted_pages() {
    use std::time::Duration;

    let (input, mut requests) = io::pipe().unwrap();
    let (replies_pipe, output) = io::pipe().unwrap();
    let (idle_tx, idle_rx) = std::sync::mpsc::channel();
    let server = thread::spawn(move || {
        evb_engine::view::serve_with_idle_timeouts(
            BufReader::new(input),
            output,
            Duration::from_millis(25),
            Duration::from_millis(80),
            || {},
            move || {
                let _ = idle_tx.send(());
            },
        )
        .unwrap();
    });

    let mut replies = BufReader::new(replies_pipe);
    let mut send = |request: &Value| -> Reply {
        serde_json::to_writer(&mut requests, request).unwrap();
        requests.write_all(b"\n").unwrap();
        requests.flush().unwrap();
        let mut line = String::new();
        replies.read_line(&mut line).unwrap();
        let header: Value = serde_json::from_str(&line).unwrap();
        let bytes = header["bytes"].as_u64().unwrap() as usize;
        let mut payload = vec![0; bytes];
        replies.read_exact(&mut payload).unwrap();
        Reply { header, payload }
    };

    let book = source("color-text-stamps-maps.djvu");
    assert_eq!(send(&open(&book, &[])).header["type"], "opened");
    idle_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("idle release after open");

    let first = send(&tile(1, 1, (60, 88), 0, [0, 0, 8, 8]));
    assert_eq!(first.header["counters"]["decodes"], 1);
    assert_eq!(first.header["counters"]["retainedBytes"], 60 * 88 * 3);

    idle_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("idle cache release did not fire for DjVu reader");

    let second = send(&tile(2, 1, (60, 88), 0, [0, 0, 8, 8]));
    assert_eq!(second.header["counters"]["decodes"], 2);
    assert_eq!(second.payload, first.payload);

    assert_eq!(send(&json!("close")).header["type"], "closed");
    drop(requests);
    server.join().unwrap();
}
